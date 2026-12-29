#![allow(clippy::unwrap_used, clippy::expect_used)]
//! B411: a `tap_item_access` plugin sees the item, and its answers mean what
//! they say.
//!
//! - A plain `Grant` opens a published item and never an unpublished one;
//!   only the explicit unpublished grant opens a draft.
//! - A `Deny` holds on a published Live item, for a viewer the published
//!   fast path would have let in through `access content`, on every surface
//!   that lists or shows items.
//! - The plugin receives the item's status and the fields it declared in its
//!   manifest, with their stored values, and no other field.
//! - `/sitemap.xml` lists only what the anonymous visitor may open.
//! - The blog author still sees and edits their own draft.
//!
//! Loads the fixture `test_item_access_facts` (see its module docs for what
//! it answers about each of its types) and `trovato_blog`. Every item and
//! user a test makes is removed when it ends.
//!
//! Requires Postgres, Redis and both plugins' `.wasm` (built by
//! `scripts/ci-build-plugins.sh`).

mod common;

use std::collections::{BTreeSet, HashMap};
use std::sync::{Arc, Mutex};

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use common::{TestApp, run_test};
use trovato_kernel::gather::{
    DisplayFormat, FilterOperator, FilterValue, JoinType, PagerConfig, PagerStyle, QueryContext,
    QueryDefinition, QueryDisplay, QueryFilter, QueryRelationship, RelationshipMode,
};
use trovato_kernel::menu::docs::{CardLink, cards};
use trovato_kernel::menu::navigation::invalidate_config_menus;
use trovato_kernel::models::item::UpdateItem;
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::models::{CreateMenuLink, Item, MenuLink};
use trovato_kernel::tap::UserContext;
use uuid::Uuid;

const FIXTURE_PLUGIN: &str = "test_item_access_facts";
const BLOG_PLUGIN: &str = "trovato_blog";

const PLAIN_TYPE: &str = "test_b411_plain";
const UNPUBLISHED_TYPE: &str = "test_b411_unpub";
const DENY_TYPE: &str = "test_b411_deny";
const FIELDS_TYPE: &str = "test_b411_fields";
/// A type no plugin answers about.
const NEUTRAL_TYPE: &str = "test_b411_neutral";

/// Held while the fixture is enabled for an app to load it: the lock
/// `common::boot_with_plugins_enabled` takes, through which `gather_counted_seed`
/// enables the same fixture and puts its status back.
const FIXTURE_LOCK: i64 = common::plugin_turns::PLUGIN_BOOT_ADVISORY_KEY;

/// Serializes seeding of the item types across binaries and shards.
const TYPE_SEED_LOCK: i64 = 0x_B411_0000_0002;

static APP: std::sync::OnceLock<TestApp> = std::sync::OnceLock::new();

fn app() -> &'static TestApp {
    APP.get_or_init(|| {
        let handle = common::shared_runtime_handle();
        std::thread::spawn(move || handle.block_on(build_app()))
            .join()
            .expect("plugin access input app init thread panicked")
    })
}

/// Enable the fixture and the blog plugin, build an app that loads them, and
/// disable the fixture again so no app built later loads it. The blog plugin
/// is on by default, so it is left on.
async fn build_app() -> TestApp {
    trovato_test_utils::env::load_dotenv();
    let database_url = std::env::var("DATABASE_URL").expect("DATABASE_URL must be set");
    common::ensure_database_migrated(&database_url).await;
    let pool = sqlx::PgPool::connect(&database_url)
        .await
        .expect("connect for fixture setup");

    let mut lock = pool.begin().await.expect("begin fixture lock");
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(FIXTURE_LOCK)
        .execute(&mut *lock)
        .await
        .expect("take the fixture lock");
    trovato_kernel::plugin::status::install_plugin(&pool, FIXTURE_PLUGIN, "1.0.0")
        .await
        .unwrap_or_else(|e| panic!("failed to install '{FIXTURE_PLUGIN}': {e:#}"));
    sqlx::query("UPDATE plugin_status SET status = 1 WHERE name = $1")
        .bind(BLOG_PLUGIN)
        .execute(&pool)
        .await
        .expect("enable the blog plugin");

    let app = TestApp::with_config(|config| {
        if std::env::var_os("PLUGINS_DIR").is_none() {
            config.plugins_dirs = vec![common::project_root().join("plugins")];
        }
    })
    .await;

    sqlx::query("UPDATE plugin_status SET status = 0 WHERE name = $1")
        .bind(FIXTURE_PLUGIN)
        .execute(&pool)
        .await
        .expect("disable the fixture plugin");
    lock.commit().await.expect("release the fixture lock");
    pool.close().await;

    seed_types(&app).await;
    app
}

/// The item types the items below are of. Permanent fixtures: found, not
/// made again, on a second run (`blog` is also seeded by other tests).
async fn seed_types(app: &TestApp) {
    let mut tx = app.db.begin().await.expect("begin type seed");
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(TYPE_SEED_LOCK)
        .execute(&mut *tx)
        .await
        .expect("take type seed lock");
    sqlx::query(
        "INSERT INTO item_type (type, label, description, has_title, title_label, \
         plugin, settings) \
         VALUES ('blog', 'Blog Post', 'A blog entry with body and tags', true, 'Title', \
         'trovato_blog', '{\"fields\": []}'::jsonb) \
         ON CONFLICT (type) DO NOTHING",
    )
    .execute(&mut *tx)
    .await
    .expect("seed the blog type");
    for item_type in [
        PLAIN_TYPE,
        UNPUBLISHED_TYPE,
        DENY_TYPE,
        FIELDS_TYPE,
        NEUTRAL_TYPE,
    ] {
        sqlx::query(
            "INSERT INTO item_type (type, label, description, has_title, title_label, \
             plugin, settings) \
             VALUES ($1, $1, 'B411 plugin access fixture type', true, 'Title', \
             'core', '{\"fields\": []}'::jsonb) \
             ON CONFLICT (type) DO NOTHING",
        )
        .bind(item_type)
        .execute(&mut *tx)
        .await
        .expect("seed a fixture type");
    }
    tx.commit().await.expect("commit type seed");
}

/// What one test made, deleted when it ends.
#[derive(Default)]
struct Made {
    users: Vec<Uuid>,
    items: Vec<Uuid>,
}

fn track(app: &TestApp) -> Arc<Mutex<Made>> {
    let made = Arc::new(Mutex::new(Made::default()));
    let pool = app.db.clone();
    let to_remove = made.clone();
    common::defer_cleanup(move || async move {
        let (users, items) = {
            let m = to_remove.lock().unwrap();
            (m.users.clone(), m.items.clone())
        };
        sqlx::query("DELETE FROM item WHERE id = ANY($1)")
            .bind(&items)
            .execute(&pool)
            .await
            .expect("remove the items");
        sqlx::query("DELETE FROM users WHERE id = ANY($1)")
            .bind(&users)
            .execute(&pool)
            .await
            .expect("remove the users");
    });
    made
}

/// A signed in user holding exactly `permissions`, with their session.
async fn signed_in(made: &Arc<Mutex<Made>>, permissions: &[&str]) -> (Uuid, String) {
    let (id, cookies) = common::user_holding(app(), "b411", permissions).await;
    made.lock().unwrap().users.push(id);
    (id, cookies)
}

/// A user row with no roles, for an author or a context built by hand.
async fn plain_user(made: &Arc<Mutex<Made>>) -> Uuid {
    plain_user_in(made, trovato_kernel::models::tenant::DEFAULT_TENANT_ID).await
}

/// [`plain_user`] on site `tenant`, the author an item of that site needs.
async fn plain_user_in(made: &Arc<Mutex<Made>>, tenant: Uuid) -> Uuid {
    let id = Uuid::now_v7();
    let name = format!("b411u{}", id.simple());
    sqlx::query("INSERT INTO users (id, name, pass, mail, tenant_id) VALUES ($1, $2, '', $3, $4)")
        .bind(id)
        .bind(&name)
        .bind(format!("{name}@example.invalid"))
        .bind(tenant)
        .execute(&app().db)
        .await
        .expect("insert user");
    made.lock().unwrap().users.push(id);
    id
}

async fn item_with(
    made: &Arc<Mutex<Made>>,
    item_type: &str,
    title: &str,
    author: Uuid,
    published: bool,
    fields: serde_json::Value,
) -> Uuid {
    item_in(
        made,
        trovato_kernel::models::tenant::DEFAULT_TENANT_ID,
        item_type,
        title,
        author,
        published,
        fields,
    )
    .await
}

/// [`item_with`] on site `tenant`.
async fn item_in(
    made: &Arc<Mutex<Made>>,
    tenant: Uuid,
    item_type: &str,
    title: &str,
    author: Uuid,
    published: bool,
    fields: serde_json::Value,
) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO item (id, type, title, fields, status, author_id, stage_id, \
                           created, changed, language, tenant_id) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $8, 'en', $9)",
    )
    .bind(id)
    .bind(item_type)
    .bind(title)
    .bind(&fields)
    .bind(i16::from(published))
    .bind(author)
    .bind(LIVE_STAGE_ID)
    .bind(chrono::Utc::now().timestamp())
    .bind(tenant)
    .execute(&app().db)
    .await
    .expect("insert item");
    made.lock().unwrap().items.push(id);
    id
}

async fn item(
    made: &Arc<Mutex<Made>>,
    item_type: &str,
    title: &str,
    author: Uuid,
    published: bool,
) -> Uuid {
    item_with(
        made,
        item_type,
        title,
        author,
        published,
        serde_json::json!({}),
    )
    .await
}

/// A word only this test's items carry.
fn marker() -> String {
    format!("bfouroneone{}", Uuid::now_v7().simple())
}

/// The status `path` answers with `cookies` (empty for the anonymous
/// visitor), and its body.
async fn get(path: &str, cookies: &str, accept: &str) -> (StatusCode, String) {
    let request = Request::get(path)
        .header(header::ACCEPT, accept)
        .body(Body::empty())
        .unwrap();
    let response = app().request_with_cookies(request, cookies).await;
    let status = response.status();
    let body = to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("read the body");
    (status, String::from_utf8_lossy(&body).into_owned())
}

/// A site of the test's own, a row of `tenant`, removed after everything the
/// test made on it (register it before [`track`], as cleanups run last first)
/// with what its sitemap requests cached.
///
/// The sitemap tests list their items on one: the default site's list of where
/// the sitemap's chunks start, which a request made before a test's items
/// existed may have left empty for a minute, would hide them (B575bq).
async fn own_tenant() -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query("INSERT INTO tenant (id, name, machine_name) VALUES ($1, $2, $2)")
        .bind(id)
        .bind(format!("b411-{}", id.simple()))
        .execute(&app().db)
        .await
        .expect("create a site");
    let db = app().db.clone();
    common::defer_cleanup(move || async move {
        for sql in [
            "DELETE FROM item WHERE tenant_id = $1",
            "DELETE FROM tenant WHERE id = $1",
        ] {
            let _ = sqlx::query(sql).bind(id).execute(&db).await;
        }
        common::forget_cached_keys(&trovato_test_utils::env::redis_url(), &format!("t:{id}:*"))
            .await;
    });
    id
}

/// Site `tenant`'s sitemap as its anonymous visitor reads it: every item
/// chunk, joined, at the routes' chunk size. The site is the test's own, so no
/// request made before its items existed has cached its list.
async fn sitemap_on(tenant: Uuid) -> String {
    trovato_kernel::tenant_scope::scope(
        trovato_kernel::tenant_scope::Scope {
            tenant,
            network_host: false,
        },
        Box::pin(common::sitemap_at_chunk_size(
            app(),
            trovato_kernel::routes::sitemap::SITEMAP_CHUNK,
        )),
    )
    .await
}

/// [`sitemap_on`] with `tenant` in scope: `sitemap_item_rows` as the visitor
/// `viewer`, checking `check` candidates at a time.
async fn sitemap_rows_on(tenant: Uuid, viewer: &UserContext, check: usize) -> BTreeSet<Uuid> {
    trovato_kernel::tenant_scope::scope(
        trovato_kernel::tenant_scope::Scope {
            tenant,
            network_host: false,
        },
        Box::pin(
            trovato_kernel::routes::sitemap::sitemap_item_rows_in_chunks(
                &app().state,
                viewer,
                check,
            ),
        ),
    )
    .await
    .expect("sitemap rows")
    .into_iter()
    .map(|(id, _)| id)
    .collect()
}

async fn page(path: &str, cookies: &str) -> StatusCode {
    get(path, cookies, "text/html").await.0
}

async fn may(id: Uuid, operation: &str, viewer: &UserContext) -> bool {
    let item = Item::find_by_id(&app().db, id)
        .await
        .expect("load")
        .expect("item exists");
    app()
        .state
        .items()
        .check_access(&item, operation, viewer)
        .await
        .expect("check")
}

/// The ids a gather of every item whose title holds `word` shows `viewer`.
async fn gathered(viewer: &UserContext, word: &str) -> BTreeSet<Uuid> {
    gather_rows(viewer, word, &[LIVE_STAGE_ID], Vec::new())
        .await
        .into_iter()
        .collect()
}

/// The item id of each row a gather of every item whose title holds `word`
/// shows `viewer` reading `stages`, joined through `relationships`, with
/// the gather's total checked against the rows it shows.
async fn gather_rows(
    viewer: &UserContext,
    word: &str,
    stages: &[Uuid],
    relationships: Vec<QueryRelationship>,
) -> Vec<Uuid> {
    let definition = QueryDefinition {
        base_table: "item".to_string(),
        filters: vec![QueryFilter {
            table_alias: None,
            field: "title".to_string(),
            operator: FilterOperator::Contains,
            value: FilterValue::String(word.to_string()),
            exposed: false,
            exposed_label: None,
            widget: Default::default(),
        }],
        relationships,
        stage_aware: true,
        ..Default::default()
    };
    let display = QueryDisplay {
        format: DisplayFormat::Table,
        items_per_page: Some(50),
        pager: PagerConfig {
            enabled: true,
            style: PagerStyle::Full,
            show_count: true,
            zero_based: false,
        },
        empty_text: None,
        header: None,
        footer: None,
        canonical_url: None,
        routes: Vec::new(),
        feed: None,
        layout: Default::default(),
    };
    let ctx = QueryContext {
        current_user_id: viewer.authenticated.then_some(viewer.id),
        viewer: Some(viewer.clone()),
        url_args: HashMap::new(),
        language: None,
        ..Default::default()
    };
    let result = app()
        .state
        .gather()
        .execute_definition_with_stages(&definition, &display, 1, HashMap::new(), stages, &ctx)
        .await
        .expect("gather executes");
    assert_eq!(
        result.total as usize,
        result.items.len(),
        "the gather's total counts what it shows"
    );
    result
        .items
        .iter()
        .filter_map(|v| v.get("id").and_then(|i| i.as_str()))
        .map(|s| Uuid::parse_str(s).expect("an id"))
        .collect()
}

/// What `viewer` finds searching `query` on Live: the page's ids after the
/// per page check, and the total.
async fn searched(viewer: &UserContext, query: &str) -> (BTreeSet<Uuid>, i64) {
    let state = &app().state;
    let visibility = state
        .items()
        .search_visibility(viewer, &[LIVE_STAGE_ID])
        .await;
    let found = state
        .search()
        .search_unrecorded(query, &visibility, 100, 0)
        .await
        .expect("search");
    let total = found.total;
    let kept = state
        .items()
        .filter_search_results(found.results, viewer)
        .await
        .into_iter()
        .map(|r| r.id)
        .collect();
    (kept, total)
}

/// The item ids in the REST list of `item_type` for the session `cookies`.
async fn rest_list(item_type: &str, cookies: &str) -> BTreeSet<Uuid> {
    let (status, body) = get(
        &format!("/api/v1/items?type={item_type}&per_page=100"),
        cookies,
        "application/json",
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let json: serde_json::Value = serde_json::from_str(&body).expect("a JSON page");
    json["data"]
        .as_array()
        .expect("a data array")
        .iter()
        .filter_map(|i| i["id"].as_str())
        .map(|s| Uuid::parse_str(s).expect("an id"))
        .collect()
}

/// 1.1: a plain Grant opens a published item to a viewer holding nothing
/// else, and neither shows nor lets them edit or delete an unpublished one,
/// whether the items have a real author or the nil author config import
/// writes.
#[test]
fn a_plain_grant_opens_a_published_item_and_never_a_draft() {
    run_test(async {
        let made = track(app());
        let author = plain_user(&made).await;
        let (viewer, cookies) = signed_in(&made, &[]).await;
        let ctx = UserContext::authenticated(viewer, Vec::new());
        for (label, by) in [("real author", author), ("nil author", Uuid::nil())] {
            let published = item(&made, PLAIN_TYPE, "Plain granted", by, true).await;
            let draft = item(&made, PLAIN_TYPE, "Plain granted draft", by, false).await;

            assert_eq!(
                page(&format!("/item/{published}"), &cookies).await,
                StatusCode::OK,
                "{label}: the plain Grant opens the published item"
            );
            assert_eq!(
                page(&format!("/item/{draft}"), &cookies).await,
                StatusCode::NOT_FOUND,
                "{label}: the plain Grant does not open the draft"
            );
            assert!(may(published, "view", &ctx).await, "{label}");
            for op in ["view", "edit", "delete"] {
                assert!(
                    !may(draft, op, &ctx).await,
                    "{label}: a plain Grant must not allow {op} on a draft"
                );
            }
            assert_ne!(
                page(&format!("/item/{draft}/edit"), &cookies).await,
                StatusCode::OK,
                "{label}: the edit form of the draft is refused"
            );
            assert_ne!(
                page(&format!("/item/{draft}/delete"), &cookies).await,
                StatusCode::OK,
                "{label}: the delete form of the draft is refused"
            );
        }
    });
}

/// 1.2: the explicit unpublished grant opens the draft, and lets a signed in
/// viewer edit and delete it. To the anonymous visitor it opens the view
/// only (B378).
#[test]
fn the_explicit_unpublished_grant_opens_the_draft() {
    run_test(async {
        let made = track(app());
        let author = plain_user(&made).await;
        let (viewer, cookies) = signed_in(&made, &[]).await;
        let ctx = UserContext::authenticated(viewer, Vec::new());
        for (label, by) in [("real author", author), ("nil author", Uuid::nil())] {
            let draft = item(
                &made,
                UNPUBLISHED_TYPE,
                "Explicitly granted draft",
                by,
                false,
            )
            .await;
            assert_eq!(
                page(&format!("/item/{draft}"), &cookies).await,
                StatusCode::OK,
                "{label}: the explicit grant opens the draft"
            );
            for op in ["view", "edit", "delete"] {
                assert!(may(draft, op, &ctx).await, "{label}: {op}");
            }
            let anonymous = UserContext::anonymous();
            assert!(may(draft, "view", &anonymous).await, "{label}");
            assert!(!may(draft, "edit", &anonymous).await, "{label}");
            assert!(!may(draft, "delete", &anonymous).await, "{label}");
        }
    });
}

/// 1.3: a plugin's Deny holds on a published Live item for a viewer holding
/// `access content`: the item page, a gather, the REST item and list, and
/// search all leave it out, while a published item no plugin denies is shown
/// everywhere. Ignored with step 4 (see the ignore reason).
#[test]
#[ignore = "B411 step 4 (a plugin Deny on the published fast path) is reverted pending a ruling: with the stock plugins it took a 1,000 item gather from p50 5.38 ms, p95 6.24 ms to p50 46.68 ms, p95 69.09 ms"]
fn a_plugin_deny_holds_on_a_published_live_item() {
    run_test(async {
        let made = track(app());
        let word = marker();
        let author = plain_user(&made).await;
        let (viewer, cookies) = signed_in(&made, &["access content"]).await;
        let ctx = UserContext::authenticated(viewer, vec!["access content".to_string()]);
        let denied = item(&made, DENY_TYPE, &format!("{word} denied"), author, true).await;
        let shown = item(&made, NEUTRAL_TYPE, &format!("{word} shown"), author, true).await;
        let denied_nil = item(
            &made,
            DENY_TYPE,
            &format!("{word} denied imported"),
            Uuid::nil(),
            true,
        )
        .await;

        assert!(!may(denied, "view", &ctx).await, "the check denies");
        assert!(!may(denied_nil, "view", &ctx).await, "the check denies");
        assert!(may(shown, "view", &ctx).await);

        assert_ne!(
            page(&format!("/item/{denied}"), &cookies).await,
            StatusCode::OK,
            "the item page"
        );
        assert_eq!(
            page(&format!("/item/{shown}"), &cookies).await,
            StatusCode::OK
        );

        assert_eq!(
            gathered(&ctx, &word).await,
            BTreeSet::from([shown]),
            "the gather"
        );

        let (status, _) = get(
            &format!("/api/v1/item/{denied}"),
            &cookies,
            "application/json",
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND, "the REST item");
        let (status, _) = get(
            &format!("/api/v1/item/{shown}"),
            &cookies,
            "application/json",
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let listed = rest_list(DENY_TYPE, &cookies).await;
        assert!(
            !listed.contains(&denied) && !listed.contains(&denied_nil),
            "the REST list"
        );
        assert!(rest_list(NEUTRAL_TYPE, &cookies).await.contains(&shown));

        let (found, total) = searched(&ctx, &word).await;
        assert_eq!(found, BTreeSet::from([shown]), "search");
        assert_eq!(total, 1, "search counts only what it shows");
    });
}

/// 1.4: the plugin decides from the item's status and the one field it
/// declared for the type, with its stored value; a field it did not declare
/// never reaches it, for that type or any other.
#[test]
fn the_plugin_reads_the_status_and_its_declared_fields() {
    run_test(async {
        let made = track(app());
        let author = plain_user(&made).await;
        let (viewer, cookies) = signed_in(&made, &[]).await;
        let nobody = UserContext::authenticated(viewer, Vec::new());
        let reader = UserContext::authenticated(
            viewer,
            vec!["access content".to_string(), "view any content".to_string()],
        );

        // Unpublished, audience open: the fixture's explicit grant, given
        // only when it sees status 0, the audience, and not the undeclared
        // `field_secret` stored beside it.
        let open = item_with(
            &made,
            FIELDS_TYPE,
            "Open draft",
            author,
            false,
            serde_json::json!({"field_audience": "open", "field_secret": "s3cret"}),
        )
        .await;
        assert!(
            may(open, "view", &nobody).await,
            "declared field and status"
        );
        assert_eq!(
            page(&format!("/item/{open}"), &cookies).await,
            StatusCode::OK
        );

        // The same status, another stored value: no grant.
        let staff = item_with(
            &made,
            FIELDS_TYPE,
            "Staff draft",
            author,
            false,
            serde_json::json!({"field_audience": "staff"}),
        )
        .await;
        assert!(!may(staff, "view", &nobody).await, "the value is read");

        // Published, audience draft_only: the plugin denies. A viewer
        // without `access content` is not on the published fast path, so the
        // Deny holds over their `view any content`. (Over `access content`
        // it is step 4's, in the ignored test below.)
        let published = item_with(
            &made,
            FIELDS_TYPE,
            "Draft only, published",
            author,
            true,
            serde_json::json!({"field_audience": "draft_only"}),
        )
        .await;
        let editor = UserContext::authenticated(viewer, vec!["view any content".to_string()]);
        assert!(!may(published, "view", &editor).await, "status 1 is read");
        // The same value on a draft: the fixture has no opinion, so the
        // reader's `view any content` decides.
        let draft = item_with(
            &made,
            FIELDS_TYPE,
            "Draft only, draft",
            author,
            false,
            serde_json::json!({"field_audience": "draft_only"}),
        )
        .await;
        assert!(may(draft, "view", &reader).await, "status 0 is read");

        // A type the plugin declared no field for: its fields never reach
        // it (the fixture denies when one does).
        let undeclared = item_with(
            &made,
            UNPUBLISHED_TYPE,
            "Fields not declared",
            author,
            false,
            serde_json::json!({"field_audience": "open"}),
        )
        .await;
        assert!(may(undeclared, "view", &nobody).await, "no field sent");
    });
}

/// 1.4, step 4's part: the declared field's Deny holds on a published item
/// over `access content` too. Ignored with step 4 (see the ignore reason).
#[test]
#[ignore = "B411 step 4 (a plugin Deny on the published fast path) is reverted pending a ruling: with the stock plugins it took a 1,000 item gather from p50 5.38 ms, p95 6.24 ms to p50 46.68 ms, p95 69.09 ms"]
fn a_declared_field_deny_holds_on_the_published_fast_path() {
    run_test(async {
        let made = track(app());
        let author = plain_user(&made).await;
        let viewer = plain_user(&made).await;
        let reader = UserContext::authenticated(
            viewer,
            vec!["access content".to_string(), "view any content".to_string()],
        );
        let published = item_with(
            &made,
            FIELDS_TYPE,
            "Draft only, published",
            author,
            true,
            serde_json::json!({"field_audience": "draft_only"}),
        )
        .await;
        assert!(!may(published, "view", &reader).await, "status 1 is read");
    });
}

/// 1.5, step 4's part: the sitemap leaves out a published Live item a plugin
/// denies to the anonymous visitor, who holds `access content`. Ignored with
/// step 4 (see the ignore reason).
#[test]
#[ignore = "B411 step 4 (a plugin Deny on the published fast path) is reverted pending a ruling: with the stock plugins it took a 1,000 item gather from p50 5.38 ms, p95 6.24 ms to p50 46.68 ms, p95 69.09 ms"]
fn the_sitemap_leaves_out_an_item_a_plugin_denies_the_anonymous_visitor() {
    run_test(async {
        let site = own_tenant().await;
        let made = track(app());
        let author = plain_user_in(&made, site).await;
        let no_fields = || serde_json::json!({});
        let denied = item_in(
            &made,
            site,
            DENY_TYPE,
            "Sitemap denied",
            author,
            true,
            no_fields(),
        )
        .await;
        let shown = item_in(
            &made,
            site,
            NEUTRAL_TYPE,
            "Sitemap shown",
            author,
            true,
            no_fields(),
        )
        .await;

        let body = sitemap_on(site).await;
        assert!(
            !body.contains(&denied.to_string()),
            "the sitemap names the denied item"
        );
        assert!(body.contains(&shown.to_string()), "{body}");
    });
}

/// 1.5: the sitemap lists the published Live items the anonymous visitor may
/// open, and nothing a plugin does not grant when the anonymous role lacks
/// `access content`.
#[test]
fn the_sitemap_lists_only_what_the_anonymous_visitor_may_open() {
    run_test(async {
        let site = own_tenant().await;
        let made = track(app());
        let author = plain_user_in(&made, site).await;
        let no_fields = || serde_json::json!({});
        let denied = item_in(
            &made,
            site,
            DENY_TYPE,
            "Sitemap denied",
            author,
            true,
            no_fields(),
        )
        .await;
        let shown = item_in(
            &made,
            site,
            NEUTRAL_TYPE,
            "Sitemap shown",
            author,
            true,
            no_fields(),
        )
        .await;
        let granted = item_in(
            &made,
            site,
            PLAIN_TYPE,
            "Sitemap granted",
            author,
            true,
            no_fields(),
        )
        .await;

        let body = sitemap_on(site).await;
        assert!(body.contains(&shown.to_string()), "{body}");

        // The anonymous role without `access content`: only a plugin's
        // grant opens an item.
        let without = UserContext::anonymous();
        let rows = sitemap_rows_on(
            site,
            &without,
            trovato_kernel::routes::sitemap::SITEMAP_CHECK_CHUNK,
        )
        .await;
        assert!(!rows.contains(&shown), "nothing grants the neutral item");
        assert!(!rows.contains(&denied));
        assert!(rows.contains(&granted), "the plugin's grant opens it");

        // Checked two candidates at a time, across chunk boundaries, the
        // answer is the same.
        assert_eq!(
            sitemap_rows_on(site, &without, 2).await,
            BTreeSet::from([granted])
        );
    });
}

/// 1.6: the blog author still sees and edits their own draft; another
/// signed in user does neither.
#[test]
fn the_blog_author_keeps_their_own_draft() {
    run_test(async {
        let made = track(app());
        let (author, author_cookies) = signed_in(&made, &["access content"]).await;
        let (other, other_cookies) = signed_in(&made, &["access content"]).await;
        let draft = item(&made, "blog", "Author's own draft", author, false).await;

        let as_author = UserContext::authenticated(author, vec!["access content".to_string()]);
        let as_other = UserContext::authenticated(other, vec!["access content".to_string()]);
        assert_eq!(
            page(&format!("/item/{draft}"), &author_cookies).await,
            StatusCode::OK
        );
        assert!(may(draft, "view", &as_author).await);
        assert!(may(draft, "edit", &as_author).await);
        assert_eq!(
            page(&format!("/item/{draft}/edit"), &author_cookies).await,
            StatusCode::OK
        );

        assert_eq!(
            page(&format!("/item/{draft}"), &other_cookies).await,
            StatusCode::NOT_FOUND
        );
        assert!(!may(draft, "view", &as_other).await);
        assert!(!may(draft, "edit", &as_other).await);
    });
}

/// A stage, removed with everything on it when the test ends.
async fn stage() -> Uuid {
    let id = common::create_test_stage(app(), "b411").await;
    let pool = app().db.clone();
    common::defer_cleanup(move || async move {
        for sql in [
            "DELETE FROM stage_item_revision WHERE stage_id = $1",
            "DELETE FROM stage_deletion WHERE stage_id = $1",
            "DELETE FROM url_alias WHERE stage_id = $1",
            "DELETE FROM menu_link WHERE stage_id = $1",
            "DELETE FROM item WHERE stage_id = $1",
            "DELETE FROM stage_publish WHERE stage_id = $1",
            "DELETE FROM stage_config WHERE tag_id = $1",
            "DELETE FROM category_tag WHERE id = $1",
        ] {
            let _ = sqlx::query(sql).bind(id).execute(&pool).await;
        }
    });
    id
}

/// The declared field decides a gather and its total, and search and its
/// total: of two drafts of the declaring type, the one whose audience the
/// plugin opens is listed and counted, the other is neither.
#[test]
fn gather_and_search_decide_from_the_declared_field() {
    run_test(async {
        let made = track(app());
        let word = marker();
        let author = plain_user(&made).await;
        let viewer = plain_user(&made).await;
        let nobody = UserContext::authenticated(viewer, Vec::new());
        let open = item_with(
            &made,
            FIELDS_TYPE,
            &format!("{word} open"),
            author,
            false,
            serde_json::json!({"field_audience": "open"}),
        )
        .await;
        item_with(
            &made,
            FIELDS_TYPE,
            &format!("{word} staff"),
            author,
            false,
            serde_json::json!({"field_audience": "staff"}),
        )
        .await;

        assert_eq!(gathered(&nobody, &word).await, BTreeSet::from([open]));
        let (found, total) = searched(&nobody, &word).await;
        assert_eq!(found, BTreeSet::from([open]), "search");
        assert_eq!(total, 1, "search counts only what the field opens");
    });
}

/// A gather in a stage decides from the fields it shows, the stage's
/// pending revision's, in its count and its page: a draft the Live fields
/// open but the pending ones do not is not listed in the stage, and the
/// other way round.
#[test]
fn a_staged_gather_decides_from_the_pending_fields() {
    run_test(async {
        let made = track(app());
        let word = marker();
        let author = plain_user(&made).await;
        let viewer = plain_user(&made).await;
        let nobody = UserContext::authenticated(viewer, Vec::new());
        let editor = UserContext::administrator(author, vec!["administer site".to_string()]);
        let staged = stage().await;

        let closed_in_stage = item_with(
            &made,
            FIELDS_TYPE,
            &format!("{word} closed in stage"),
            author,
            false,
            serde_json::json!({"field_audience": "open"}),
        )
        .await;
        let opened_in_stage = item_with(
            &made,
            FIELDS_TYPE,
            &format!("{word} opened in stage"),
            author,
            false,
            serde_json::json!({"field_audience": "staff"}),
        )
        .await;
        for (id, audience) in [(closed_in_stage, "staff"), (opened_in_stage, "open")] {
            app()
                .state
                .items()
                .update_in_stage(
                    id,
                    UpdateItem {
                        title: None,
                        status: None,
                        promote: None,
                        sticky: None,
                        fields: Some(serde_json::json!({"field_audience": audience})),
                        log: None,
                        stage_id: None,
                        author_id: None,
                        created: None,
                    },
                    staged,
                    &editor,
                )
                .await
                .expect("edit in the stage")
                .expect("the item exists");
        }

        assert_eq!(
            gathered(&nobody, &word).await,
            BTreeSet::from([closed_in_stage]),
            "Live shows the Live fields"
        );
        let rows = gather_rows(&nobody, &word, &[staged, LIVE_STAGE_ID], Vec::new()).await;
        assert_eq!(rows, vec![opened_in_stage], "the stage shows its own");
    });
}

/// A gather joined to a table with several rows per item decides every row
/// of an item from that item's fields: none of the rows of a published item
/// the declared field denies is shown, and every row of one it does not is.
#[test]
fn every_joined_row_of_an_item_is_decided_from_its_fields() {
    run_test(async {
        common::ensure_translation_table(app());
        let made = track(app());
        let word = marker();
        let author = plain_user(&made).await;
        let viewer = plain_user(&made).await;
        // `view any content` without `access content`: not the published
        // fast path, so the plugin decides.
        let editor = UserContext::authenticated(viewer, vec!["view any content".to_string()]);
        let denied = item_with(
            &made,
            FIELDS_TYPE,
            &format!("{word} denied"),
            author,
            true,
            serde_json::json!({"field_audience": "draft_only"}),
        )
        .await;
        let shown = item_with(
            &made,
            FIELDS_TYPE,
            &format!("{word} shown"),
            author,
            true,
            serde_json::json!({"field_audience": "staff"}),
        )
        .await;
        let ids = vec![denied, shown];
        let pool = app().db.clone();
        common::defer_cleanup(move || async move {
            sqlx::query("DELETE FROM item_translation WHERE item_id = ANY($1)")
                .bind(&ids)
                .execute(&pool)
                .await
                .expect("remove the translations");
        });
        for id in [denied, shown] {
            for language in ["de", "fr"] {
                sqlx::query(
                    "INSERT INTO item_translation (item_id, language, title, fields) \
                     VALUES ($1, $2, 'b411', '{}'::jsonb)",
                )
                .bind(id)
                .bind(language)
                .execute(&app().db)
                .await
                .expect("insert a translation");
            }
        }

        let translations = QueryRelationship {
            name: "tr".to_string(),
            target_table: "item_translation".to_string(),
            join_type: JoinType::Left,
            local_field: "id".to_string(),
            foreign_field: "item_id".to_string(),
            mode: RelationshipMode::Join,
            conditions: Vec::new(),
            local_table: None,
        };
        let rows = gather_rows(&editor, &word, &[LIVE_STAGE_ID], vec![translations]).await;
        assert_eq!(rows, vec![shown, shown], "two rows of the shown item only");
    });
}

/// A plugin that declared fields for the type and could not be asked,
/// because the item's declared field makes its input too large, counts as a
/// Deny: the role permission does not open what the plugin never saw.
#[test]
fn a_declaring_plugin_that_cannot_be_asked_refuses() {
    run_test(async {
        let made = track(app());
        let author = plain_user(&made).await;
        let viewer = plain_user(&made).await;
        let editor = UserContext::authenticated(viewer, vec!["view any content".to_string()]);
        let small = item_with(
            &made,
            FIELDS_TYPE,
            "Small audience draft",
            author,
            false,
            serde_json::json!({"field_audience": "staff"}),
        )
        .await;
        assert!(may(small, "view", &editor).await, "the role decides");

        // Over the 8 MiB a plugin's input may be.
        let huge = item_with(
            &made,
            FIELDS_TYPE,
            "Huge audience draft",
            author,
            false,
            serde_json::json!({"field_audience": "x".repeat(9 * 1024 * 1024)}),
        )
        .await;
        assert!(
            !may(huge, "view", &editor).await,
            "a plugin that never saw the item cannot be overruled by a role"
        );
    });
}

/// A docs card is decided on the page as stored, as the page itself is: a
/// translation that says otherwise in a field the plugin reads opens nothing.
#[test]
fn a_translation_does_not_open_a_docs_card_a_plugin_refuses() {
    run_test(async {
        let app = app();
        common::ensure_translation_table(app);
        app.ensure_plugin_enabled("trovato_content_translation")
            .await;
        let made = track(app);
        let author = plain_user(&made).await;
        let mut paths = Vec::new();
        for audience in ["draft_only", "everyone"] {
            let fields = |audience: &str, body: &str| serde_json::json!({ "field_audience": audience, "field_body": body });
            let id = item_with(
                &made,
                FIELDS_TYPE,
                audience,
                author,
                true,
                fields(audience, "English."),
            )
            .await;
            sqlx::query(
                "INSERT INTO item_translation (item_id, language, title, fields) \
                 VALUES ($1, 'it', 'Guida', $2)",
            )
            .bind(id)
            .bind(fields("everyone", "Italiano."))
            .execute(&app.db)
            .await
            .unwrap();
            let link = MenuLink::create(
                &app.db,
                CreateMenuLink {
                    menu_name: Some("docs".to_string()),
                    path: format!("/item/{id}"),
                    title: audience.to_string(),
                    parent_id: None,
                    weight: None,
                    hidden: None,
                    plugin: None,
                    stage_id: Some(LIVE_STAGE_ID),
                },
            )
            .await
            .unwrap();
            let db = app.db.clone();
            common::defer_cleanup(move || async move {
                MenuLink::delete(&db, link.id).await.ok();
                invalidate_config_menus();
            });
            paths.push(format!("/it/item/{id}"));
        }
        invalidate_config_menus();

        // Without `access content`, whose fast path asks no plugin about a
        // published item.
        let viewer = UserContext::authenticated(author, vec!["view any content".to_string()]);
        let links: Vec<CardLink<'_>> = paths
            .iter()
            .map(|path| CardLink { title: "", path })
            .collect();
        let cards = cards(&app.state, &viewer, "it", &links).await;
        let openings: Vec<_> = cards.iter().map(|c| c.summary.as_deref()).collect();
        assert_eq!(openings, [None, Some("Italiano.")]);
    });
}
