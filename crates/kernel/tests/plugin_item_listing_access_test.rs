#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Plugin item listings go through the access rule (B435).
//!
//! `trovato_series` listed a series' parts and `trovato_book` listed a book's
//! pages and every book's page count from `query-raw`, which sees no stage,
//! group or access rule, so a viewer saw the title, link and count of parts
//! `ItemService::check_access` denies them. Both now pass what they found
//! through the `visible-items` host call before they show or count it.
//!
//! The fixture is a series of five blog posts and a book of six pages (a
//! root, a public page, a page in a private group with a public child, an
//! unpublished page, a page on an Internal stage). Four viewers (an
//! outsider, a member of the group, an editor who bypasses group rules and
//! may view any of the types, an administrator) each load the real item
//! pages and the book screen through the real plugin wasm, and what they are
//! shown is compared with what `check_access` answers for them.
//!
//! The `visible-items` host call itself is asserted for input order, unknown
//! ids dropped and the 1,000 id cap.
//!
//! Requires Postgres + Redis, and the `trovato_book` and `trovato_series`
//! wasm (`./scripts/ci-build-plugins.sh`).

mod common;

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode};
use common::{TestApp, defer_cleanup};
use trovato_kernel::group::{
    GroupContentType, GroupRole, GroupType, GroupVisibility, MemberState, RoleScope,
};
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::models::{CreateItem, ItemType, User};
use trovato_kernel::tap::UserContext;
use trovato_sdk::host_errors;
use uuid::Uuid;

const PLUGINS: [&str; 2] = ["trovato_book", "trovato_series"];
const AUTH: &str = "authenticated user";
const ANON: &str = "anonymous user";

static APP: std::sync::OnceLock<TestApp> = std::sync::OnceLock::new();

fn app() -> &'static TestApp {
    APP.get_or_init(|| {
        let handle = common::shared_runtime_handle();
        std::thread::spawn(move || {
            handle.block_on(common::plugin_turns::in_plugin_status_turns(
                &PLUGINS,
                build_app(),
            ))
        })
        .join()
        .expect("listing access fixture app init thread panicked")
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
    for plugin in PLUGINS {
        trovato_kernel::plugin::status::install_plugin(&pool, plugin, "0.99.0")
            .await
            .unwrap_or_else(|e| panic!("failed to install '{plugin}': {e:#}"));
    }
    // `trovato_series` decorates `blog` items; make sure the type exists.
    sqlx::query(
        "INSERT INTO item_type (type, label, description, has_title, title_label, plugin, settings) \
         VALUES ('blog', 'Blog', '', true, 'Title', 'core', '{}'::jsonb) \
         ON CONFLICT (type) DO NOTHING",
    )
    .execute(&pool)
    .await
    .expect("seed blog type");
    pool.close().await;

    TestApp::with_config(|config| {
        if std::env::var_os("PLUGINS_DIR").is_none() {
            config.plugins_dirs = vec![common::project_root().join("plugins")];
        }
    })
    .await
}

/// Everything the test made.
#[derive(Clone)]
struct Fixture {
    app: &'static TestApp,
    marker: String,
    doc: String,
    group_type: String,
    stage: Arc<Mutex<Option<Uuid>>>,
    users: Arc<Mutex<Vec<Uuid>>>,
}

impl Fixture {
    async fn new(app: &'static TestApp) -> Self {
        let sfx = Uuid::now_v7().simple().to_string();
        let sfx = sfx[sfx.len() - 10..].to_string();
        let fx = Self {
            app,
            marker: format!("b435m{sfx}"),
            doc: format!("b435d{sfx}"),
            group_type: format!("b435g{sfx}"),
            stage: Arc::default(),
            users: Arc::default(),
        };
        let deferred = fx.clone();
        defer_cleanup(move || async move { deferred.cleanup().await });
        app.state
            .content_types()
            .create(
                &fx.doc,
                "B435 doc",
                None,
                serde_json::json!({ "fields": [] }),
            )
            .await
            .expect("create doc type");
        fx
    }

    fn private_type(&self) -> GroupType {
        let mut t = GroupType::new(&self.group_type, "Private", GroupVisibility::Private);
        t.content_types = [self.doc.as_str(), "blog"]
            .iter()
            .map(|item_type| GroupContentType {
                item_type: item_type.to_string(),
                cardinality: 1,
            })
            .collect();
        t.roles = vec![
            GroupRole {
                name: "visitor".into(),
                label: "visitor".into(),
                scope: RoleScope::Outsider,
                site_roles: vec![ANON.into(), AUTH.into()],
                admin: false,
                permissions: vec!["view group".into(), "view content".into()],
            },
            GroupRole {
                name: "member".into(),
                label: "member".into(),
                scope: RoleScope::Insider,
                site_roles: vec![AUTH.into()],
                admin: false,
                permissions: vec!["view group".into(), "view content".into()],
            },
        ];
        t
    }

    async fn person(&self, prefix: &str, permissions: &[&str]) -> (Uuid, String) {
        let (id, cookies) = common::user_holding(self.app, prefix, permissions).await;
        self.users.lock().unwrap().push(id);
        (id, cookies)
    }

    async fn administrator(&self) -> (Uuid, String) {
        let name = format!("b435admin{}", Uuid::now_v7().simple());
        let cookies = self
            .app
            .create_and_login_admin(&name, "test-password-123", &format!("{name}@example.com"))
            .await;
        let id: Uuid = sqlx::query_scalar("SELECT id FROM users WHERE name = $1")
            .bind(&name)
            .fetch_one(&self.app.db)
            .await
            .expect("admin id");
        self.users.lock().unwrap().push(id);
        (id, cookies)
    }

    /// One item; its title carries the marker and the label.
    async fn item(
        &self,
        item_type: &str,
        label: &str,
        status: i16,
        stage: Uuid,
        fields: serde_json::Value,
    ) -> Uuid {
        self.app
            .state
            .items()
            .create(
                CreateItem {
                    item_type: item_type.to_string(),
                    title: format!("{} {label}", self.marker),
                    author_id: Uuid::nil(),
                    status: Some(status),
                    promote: Some(0),
                    sticky: Some(0),
                    fields: Some(fields),
                    stage_id: Some(stage),
                    language: Some("en".to_string()),
                    log: Some("B435 listing access test".to_string()),
                },
                &UserContext::administrator(Uuid::nil(), vec![]),
            )
            .await
            .expect("create item")
            .id
    }

    async fn page_row(&self, item: Uuid, book: Uuid, parent: Option<Uuid>) {
        sqlx::query(
            "INSERT INTO book_page (item_id, book_id, parent_item_id, weight) \
             VALUES ($1, $2, $3, 0)",
        )
        .bind(item)
        .bind(book)
        .bind(parent)
        .execute(&self.app.db)
        .await
        .expect("insert book_page");
    }

    async fn cleanup(&self) {
        let db = &self.app.db;
        let ids: Vec<Uuid> = sqlx::query_scalar("SELECT id FROM item WHERE title LIKE $1")
            .bind(format!("%{}%", self.marker))
            .fetch_all(db)
            .await
            .unwrap_or_default();
        let users: Vec<Uuid> = self.users.lock().unwrap().clone();
        sqlx::query("DELETE FROM book_page WHERE item_id = ANY($1) OR book_id = ANY($1)")
            .bind(&ids)
            .execute(db)
            .await
            .ok();
        sqlx::query(
            "DELETE FROM group_relationship WHERE group_id = ANY($1) \
             OR (target_type = 'item' AND target_id = ANY($1)) \
             OR (target_type = 'user' AND target_id = ANY($2))",
        )
        .bind(&ids)
        .bind(&users)
        .execute(db)
        .await
        .ok();
        sqlx::query("DELETE FROM group_stats WHERE group_id = ANY($1)")
            .bind(&ids)
            .execute(db)
            .await
            .ok();
        let _ = self.app.state.groups().delete_type(&self.group_type).await;
        sqlx::query("DELETE FROM item WHERE id = ANY($1)")
            .bind(&ids)
            .execute(db)
            .await
            .ok();
        for t in [&self.doc, &self.group_type] {
            let _ = ItemType::delete(db, t).await;
        }
        let stage = *self.stage.lock().unwrap();
        if let Some(stage) = stage {
            let _ = trovato_kernel::models::stage::Stage::delete(db, stage).await;
        }
        sqlx::query("DELETE FROM users WHERE id = ANY($1)")
            .bind(&users)
            .execute(db)
            .await
            .ok();
    }
}

async fn get(app: &TestApp, cookies: &str, path: &str) -> (StatusCode, String) {
    let resp = app
        .request_with_cookies(
            Request::get(path)
                .header("x-forwarded-for", common::test_ip_for(cookies))
                .body(Body::empty())
                .unwrap(),
            cookies,
        )
        .await;
    let status = resp.status();
    let bytes = to_bytes(resp.into_body(), 4 * 1024 * 1024).await.unwrap();
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

/// The part of `html` from `open` to the next `close`.
fn between<'a>(html: &'a str, open: &str, close: &str) -> Option<&'a str> {
    let start = html.find(open)?;
    let end = start + html[start..].find(close)?;
    Some(&html[start..end])
}

/// The item ids linked as `/item/{id}` in `html`.
fn linked_ids(html: &str) -> BTreeSet<Uuid> {
    html.split("href=\"/item/")
        .skip(1)
        .filter_map(|rest| rest.get(..36)?.parse().ok())
        .collect()
}

struct Viewer {
    name: &'static str,
    cookies: String,
    ctx: UserContext,
}

/// The ids of `candidates` `viewer` may view by `check_access`.
async fn allowed(app: &TestApp, viewer: &Viewer, candidates: &[Uuid]) -> BTreeSet<Uuid> {
    let mut out = BTreeSet::new();
    for id in candidates {
        let item = app.state.items().load(*id).await.unwrap().expect("item");
        if app
            .state
            .items()
            .check_access(&item, "view", &viewer.ctx)
            .await
            .unwrap()
        {
            out.insert(*id);
        }
    }
    out
}

#[test]
fn series_and_book_listings_show_a_viewer_only_what_check_access_allows() {
    common::run_test(async {
        let app = app();
        let fx = Fixture::new(app).await;
        let groups = app.state.groups();
        groups
            .save_type(&fx.private_type())
            .await
            .expect("save group type");
        let internal = common::create_test_stage(app, "b435").await;
        *fx.stage.lock().unwrap() = Some(internal);

        let view_any_doc = format!("view any {}", fx.doc);
        let (outsider_id, outsider_cookies) = fx.person("b435out", &["administer books"]).await;
        let (member, member_cookies) = fx.person("b435mem", &["administer books"]).await;
        let (editor_id, editor_cookies) = fx
            .person(
                "b435ed",
                &[
                    "administer books",
                    "bypass group access",
                    "view any blog",
                    &view_any_doc,
                ],
            )
            .await;
        let (admin_id, admin_cookies) = fx.administrator().await;

        // The series: public, in the private group, unpublished, Internal.
        let series_title = format!("{} series", fx.marker);
        let series_fields =
            serde_json::json!({ "field_series_title": series_title, "field_body": "B435 body" });
        let mut series = Vec::new();
        for (label, status, stage) in [
            ("alpha public", 1, LIVE_STAGE_ID),
            ("bravo grouped", 1, LIVE_STAGE_ID),
            ("charlie unpublished", 0, LIVE_STAGE_ID),
            ("delta internal", 1, internal),
            ("echo public", 1, LIVE_STAGE_ID),
        ] {
            series.push(
                fx.item("blog", label, status, stage, series_fields.clone())
                    .await,
            );
            // Distinct creation times keep the plugin's ORDER BY created stable.
            sqlx::query("UPDATE item SET created = created + $2 WHERE id = $1")
                .bind(series[series.len() - 1])
                .bind(series.len() as i64)
                .execute(&app.db)
                .await
                .unwrap();
        }
        let series_grouped = series[1];

        // The book: root, public page, grouped page with a public child,
        // unpublished page, Internal page.
        let none = serde_json::json!({});
        let root = fx
            .item(&fx.doc, "book root", 1, LIVE_STAGE_ID, none.clone())
            .await;
        let public = fx
            .item(&fx.doc, "page public", 1, LIVE_STAGE_ID, none.clone())
            .await;
        let grouped = fx
            .item(&fx.doc, "page grouped", 1, LIVE_STAGE_ID, none.clone())
            .await;
        let child = fx
            .item(
                &fx.doc,
                "page child of grouped",
                1,
                LIVE_STAGE_ID,
                none.clone(),
            )
            .await;
        let draft = fx
            .item(&fx.doc, "page unpublished", 0, LIVE_STAGE_ID, none.clone())
            .await;
        let staged = fx
            .item(&fx.doc, "page internal", 1, internal, none.clone())
            .await;
        fx.page_row(root, root, None).await;
        fx.page_row(public, root, Some(root)).await;
        fx.page_row(grouped, root, Some(root)).await;
        fx.page_row(child, root, Some(grouped)).await;
        fx.page_row(draft, root, Some(root)).await;
        fx.page_row(staged, root, Some(root)).await;
        let pages = [root, public, grouped, child, draft, staged];

        let creator = UserContext::administrator(Uuid::nil(), vec![]);
        let group = groups
            .create_group(&fx.group_type, &format!("{} group", fx.marker), 1, &creator)
            .await
            .expect("create group")
            .id;
        groups
            .add_content(group, series_grouped)
            .await
            .expect("group a part");
        groups
            .add_content(group, grouped)
            .await
            .expect("group a page");
        groups
            .add_member(group, member, MemberState::Active)
            .await
            .expect("member");

        let mut viewers = Vec::new();
        for (name, id, cookies) in [
            ("outsider", outsider_id, outsider_cookies),
            ("member", member, member_cookies),
            ("editor", editor_id, editor_cookies),
            ("administrator", admin_id, admin_cookies),
        ] {
            let user = User::find_by_id(&app.db, id).await.unwrap().expect("user");
            let ctx = app
                .state
                .permissions()
                .user_context_fresh(&user)
                .await
                .unwrap();
            viewers.push(Viewer { name, cookies, ctx });
        }

        let mut failures: Vec<String> = Vec::new();
        let mut seen_sets: Vec<BTreeSet<Uuid>> = Vec::new();
        for viewer in &viewers {
            // ---- series -------------------------------------------------
            // The plugin's query only lists published parts; of those, the
            // viewer is shown what check_access allows.
            let published: Vec<Uuid> = series
                .iter()
                .copied()
                .filter(|id| *id != series[2])
                .collect();
            let may = allowed(app, viewer, &published).await;
            let expected: Vec<Uuid> = published
                .iter()
                .copied()
                .filter(|i| may.contains(i))
                .collect();
            for (pos, id) in expected.iter().enumerate() {
                let (status, html) = get(app, &viewer.cookies, &format!("/item/{id}")).await;
                if *id == series[3] {
                    // Allowed but not on the page the request reads (the
                    // Internal stage): nothing to render here.
                    continue;
                }
                assert_eq!(
                    status,
                    StatusCode::OK,
                    "{} reads the part {id}",
                    viewer.name
                );
                let nav = between(&html, "<nav class=\"series-nav\"", "</nav>").unwrap_or("");
                if expected.len() < 2 {
                    if !nav.is_empty() {
                        failures.push(format!("{}: nav for a series of one", viewer.name));
                    }
                    continue;
                }
                let want = format!("Part {} of {}", pos + 1, expected.len());
                if !nav.contains(&want) {
                    failures.push(format!(
                        "{} on {id}: expected '{want}' in {nav}",
                        viewer.name
                    ));
                }
                let links = linked_ids(nav);
                // Exactly the neighbours the viewer may open are linked.
                let neighbours: BTreeSet<Uuid> = [pos.checked_sub(1), Some(pos + 1)]
                    .into_iter()
                    .flatten()
                    .filter_map(|at| expected.get(at).copied())
                    .collect();
                if links != neighbours {
                    failures.push(format!(
                        "{} on {id}: nav links {links:?}, expected {neighbours:?}",
                        viewer.name
                    ));
                }
                for hidden in series.iter().filter(|s| !expected.contains(s)) {
                    if links.contains(hidden) {
                        failures.push(format!("{} is linked a hidden part {hidden}", viewer.name));
                    }
                }
                for (label, hidden) in ["bravo", "charlie", "delta"].iter().zip([1, 2, 3]) {
                    if !expected.contains(&series[hidden])
                        && nav.contains(&format!("{} {label}", fx.marker))
                    {
                        failures.push(format!("{} sees the title of {label}", viewer.name));
                    }
                }
            }
            seen_sets.push(may.clone());

            // ---- book ---------------------------------------------------
            let may_pages = allowed(app, viewer, &pages).await;
            let (status, html) = get(app, &viewer.cookies, &format!("/item/{root}")).await;
            assert_eq!(status, StatusCode::OK, "{} reads the root", viewer.name);
            let tree = between(&html, "<div class=\"book-nav__tree\"", "</nav>").unwrap_or("");
            let shown = linked_ids(tree);
            let want: BTreeSet<Uuid> = may_pages.clone();
            if shown != want {
                failures.push(format!(
                    "{} outline shows {} pages, check_access allows {}",
                    viewer.name,
                    shown.len(),
                    want.len()
                ));
            }
            // Counts, on the book list.
            let (status, html) = get(app, &viewer.cookies, "/admin/structure/books").await;
            assert_eq!(status, StatusCode::OK, "{} book list", viewer.name);
            let row = format!("/admin/structure/books/{root}\">");
            let count = between(&html, &row, "</tr>")
                .and_then(|r| r.split("<td>").nth(1))
                .and_then(|c| c.trim_end_matches("</td>").trim().parse::<usize>().ok());
            if count != Some(want.len()) {
                failures.push(format!(
                    "{} book list counts {count:?}, check_access allows {}",
                    viewer.name,
                    want.len()
                ));
            }
        }

        // The viewers must differ, or the test proves nothing.
        assert!(
            seen_sets[0].len() < seen_sets[3].len(),
            "the outsider sees less than the administrator"
        );
        let by_name = |n: &str| viewers.iter().position(|v| v.name == n).unwrap();
        let outsider = &seen_sets[by_name("outsider")];
        assert!(
            !outsider.contains(&series_grouped),
            "outsider is kept out of the group"
        );
        assert!(
            seen_sets[by_name("member")].contains(&series_grouped),
            "a member may open the grouped part"
        );
        assert!(
            allowed(
                app,
                &viewers[by_name("outsider")],
                &[grouped, draft, staged]
            )
            .await
            .is_empty(),
            "the outsider may open none of the hidden pages"
        );

        assert!(failures.is_empty(), "{failures:#?}");

        // ---- the host call ---------------------------------------------
        let items = app.state.items();
        let outsider_ctx = viewers[by_name("outsider")].ctx.clone();
        let unknown = Uuid::now_v7();
        let asked = vec![public, unknown, grouped, root, public, child];
        let answer = visible_items(items, &outsider_ctx, &asked).await;
        assert_eq!(
            answer,
            Ok(vec![public, root, child]),
            "input order, unknown dropped, hidden dropped, repeats once"
        );
        let reversed = vec![child, root, public];
        assert_eq!(
            visible_items(items, &outsider_ctx, &reversed).await,
            Ok(reversed.clone()),
            "the answer follows the order asked"
        );
        let too_many: Vec<Uuid> = (0..1001).map(|_| Uuid::now_v7()).collect();
        assert_eq!(
            visible_items(items, &outsider_ctx, &too_many).await,
            Err(host_errors::ERR_ITEM_VISIBLE_IDS_TOO_MANY)
        );
        let exactly: Vec<Uuid> = (0..1000).map(|_| Uuid::now_v7()).collect();
        assert_eq!(
            visible_items(items, &outsider_ctx, &exactly).await,
            Ok(Vec::new()),
            "1,000 ids are accepted"
        );
    });
}

/// Call `visible-items` through the real linker as `user`.
async fn visible_items(
    items: &Arc<trovato_kernel::content::ItemService>,
    user: &UserContext,
    ids: &[Uuid],
) -> Result<Vec<Uuid>, i32> {
    use trovato_kernel::plugin::limits::ResourceLimits;
    use trovato_kernel::plugin::{DbPolicy, PluginState};
    use trovato_kernel::tap::{RequestServices, RequestState};
    use wasmtime::{Engine, Linker, Module, Store};

    let ids_json =
        serde_json::to_string(&ids.iter().map(|i| i.to_string()).collect::<Vec<_>>()).unwrap();
    let operation = "view";
    let escape = |s: &str| s.replace('\\', "\\\\").replace('"', "\\\"");
    let (out_at, op_at) = (200_000, 150_000);
    let wat = format!(
        r#"
(module
  (import "trovato:kernel/item-api" "visible-items"
    (func $call (param i32 i32 i32 i32 i32 i32) (result i32)))
  (memory (export "memory") 16)
  (data (i32.const 0) "{ids}")
  (data (i32.const {op_at}) "{op}")
  (func (export "run") (result i32)
    (call $call (i32.const 0) (i32.const {ids_len})
      (i32.const {op_at}) (i32.const {op_len})
      (i32.const {out_at}) (i32.const 300000))))
"#,
        ids = escape(&ids_json),
        op = operation,
        ids_len = ids_json.len(),
        op_len = operation.len(),
    );

    let engine = Engine::new(&wasmtime::Config::new()).unwrap();
    let mut linker: Linker<PluginState> = Linker::new(&engine);
    trovato_kernel::host::register_all(&mut linker).expect("register host functions");
    let module = Module::new(&engine, &wat).expect("compile probe");
    let pool = items_pool(items).await;
    let services = RequestServices::for_background(pool, None, None, reqwest::Client::new());
    services.set_item_service(items);
    let state = PluginState::with_db_policy(
        RequestState::new(user.clone(), services),
        "visible_probe".to_string(),
        Arc::new(DbPolicy::default()),
        ResourceLimits::default(),
    );
    let mut store = Store::new(&engine, state);
    let instance = linker
        .instantiate_async(&mut store, &module)
        .await
        .expect("instantiate");
    let run = instance
        .get_typed_func::<(), i32>(&mut store, "run")
        .unwrap();
    let code = run.call_async(&mut store, ()).await.expect("run");
    if code < 0 {
        return Err(code);
    }
    let memory = instance.get_memory(&mut store, "memory").unwrap();
    let mut buf = vec![0u8; code as usize];
    memory.read(&store, out_at as usize, &mut buf).unwrap();
    let found: Vec<String> = serde_json::from_slice(&buf).unwrap();
    Ok(found.iter().map(|s| s.parse().unwrap()).collect())
}

async fn items_pool(_items: &Arc<trovato_kernel::content::ItemService>) -> sqlx::PgPool {
    app().db.clone()
}
