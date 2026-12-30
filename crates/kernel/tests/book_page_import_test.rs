#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Book outlines in an import file: the `book_page` record (BG61).
//!
//! A `host` mode app with the real `trovato_book` plugin, two sites, and the
//! plugin enabled on site one only. Imports run as `trovato import --site`
//! does, inside the site's scope; a book page is then fetched from the site's
//! own host and must carry its outline navigation. Export is the `trovato
//! export books` command, run as a process.
//!
//! Requires Postgres + Redis and the plugins built
//! (`./scripts/ci-build-plugins.sh`).

mod common;

use std::process::Stdio;

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use common::{TestApp, defer_cleanup, run_test};
use serde_json::{Value, json};
use tokio::process::Command;
use trovato_kernel::import::{self, ImportReport};
use trovato_kernel::middleware::TenantResolution;
use trovato_kernel::plugin::site_plugins::{self, SitePolicy};
use trovato_kernel::tenant_scope::{self, Scope};
use uuid::Uuid;

const NETWORK_HOST: &str = "network.bg61-book-import-test.invalid";
const BASE_DOMAIN: &str = "bg61-book-import-test.invalid";
const PLUGIN: &str = "trovato_book";
/// The advisory lock name that serialises the plugin catalogue rows across processes.
const CATALOGUE_LOCK: &str = "plugin:trovato_book:status";
const PASSWORD: &str = "test-password-123";

/// 2014-01-01 and 2016-01-01 (UTC).
const Y2014: i64 = 1_388_534_400;
const Y2016: i64 = 1_451_606_400;

static APP: std::sync::OnceLock<TestApp> = std::sync::OnceLock::new();

/// Taken by every test for its whole length: they share the plugin's
/// catalogue rows.
static PLUGIN_TURN: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn database_url() -> String {
    trovato_test_utils::env::load_dotenv();
    std::env::var("DATABASE_URL").expect("DATABASE_URL must be set")
}

/// The `host` mode app, `trovato_book` enabled network wide when it was
/// built. Its catalogue row is removed once it is built; each test adds it
/// back with [`catalogue`].
fn app() -> &'static TestApp {
    APP.get_or_init(|| {
        let handle = common::shared_runtime_handle();
        std::thread::spawn(move || {
            handle.block_on(async {
                let url = database_url();
                common::ensure_database_migrated(&url).await;
                let pool = sqlx::PgPool::connect(&url).await.expect("connect");
                // The catalogue row exists only while this build runs: another
                // process of this binary must not read or delete it meanwhile.
                let mut held = pool.acquire().await.expect("a connection for the lock");
                sqlx::query("SELECT pg_advisory_lock(hashtextextended($1, 0))")
                    .bind(CATALOGUE_LOCK)
                    .execute(&mut *held)
                    .await
                    .expect("take the catalogue");
                trovato_kernel::plugin::status::install_plugin(&pool, PLUGIN, "0.99.0")
                    .await
                    .expect("enable the plugin");
                let built = tokio::spawn(TestApp::with_config(|config| {
                    if std::env::var_os("PLUGINS_DIR").is_none() {
                        config.plugins_dirs = vec![common::project_root().join("plugins")];
                    }
                    config.database_max_connections = 8;
                    config.runtime.tenant_resolution = TenantResolution::Host;
                    config.runtime.network_host = Some(NETWORK_HOST.to_string());
                    config.runtime.base_domain = Some(BASE_DOMAIN.to_string());
                }))
                .await;
                sqlx::query("DELETE FROM plugin_status WHERE name = $1")
                    .bind(PLUGIN)
                    .execute(&pool)
                    .await
                    .expect("remove the plugin's status");
                sqlx::query("SELECT pg_advisory_unlock(hashtextextended($1, 0))")
                    .bind(CATALOGUE_LOCK)
                    .execute(&mut *held)
                    .await
                    .expect("release the catalogue");
                drop(held);
                pool.close().await;
                match built {
                    Ok(app) => app,
                    Err(e) if e.is_panic() => std::panic::resume_unwind(e.into_panic()),
                    Err(e) => panic!("the app build was cancelled: {e}"),
                }
            })
        })
        .join()
        .expect("book import test app init thread panicked")
    })
}

/// Put the plugin in the catalogue as `operator_assigned` for the length of
/// the calling test, and remove every row of its afterwards.
async fn catalogue(app: &TestApp) {
    let db = app.db.clone();
    defer_cleanup(move || async move {
        for sql in [
            "DELETE FROM plugin_tenant WHERE plugin = $1",
            "DELETE FROM plugin_site_policy WHERE plugin = $1",
            "DELETE FROM plugin_status WHERE name = $1",
        ] {
            let _ = sqlx::query(sql).bind(PLUGIN).execute(&db).await;
        }
        let _ = site_plugins::reload(&db).await;
    });
    trovato_kernel::plugin::status::install_plugin(&app.db, PLUGIN, "0.99.0")
        .await
        .expect("put the plugin in the catalogue");
    site_plugins::set_policy(&app.db, PLUGIN, SitePolicy::OperatorAssigned)
        .await
        .expect("set the plugin's policy");
}

fn suffix() -> String {
    Uuid::now_v7().simple().to_string()[20..].to_string()
}

/// A site made through the production service, removed with every row it
/// holds when the test ends: its machine name, id and primary address.
async fn seed_site(app: &TestApp, label: &str, owner: Uuid) -> (String, Uuid, String) {
    let machine = format!("{label}-{}", suffix());
    {
        let (db, machine) = (app.db.clone(), machine.clone());
        defer_cleanup(move || async move {
            let tenant: Option<Uuid> =
                sqlx::query_scalar("SELECT id FROM tenant WHERE machine_name = $1")
                    .bind(&machine)
                    .fetch_optional(&db)
                    .await
                    .ok()
                    .flatten();
            let Some(tenant) = tenant else { return };
            for sql in [
                "DELETE FROM plugin_tenant WHERE tenant_id = $1",
                "DELETE FROM user_tenant_role WHERE tenant_id = $1",
                "DELETE FROM user_tenant WHERE tenant_id = $1",
                "DELETE FROM role_permissions WHERE role_id IN (SELECT id FROM roles WHERE tenant_id = $1)",
                "DELETE FROM roles WHERE tenant_id = $1",
                "DELETE FROM tenant_domain WHERE tenant_id = $1",
                "DELETE FROM site_config WHERE tenant_id = $1",
                "DELETE FROM tenant WHERE id = $1",
            ] {
                let _ = sqlx::query(sql).bind(tenant).execute(&db).await;
            }
            trovato_kernel::cache::generation::bump(
                trovato_kernel::cache::generation::CacheKind::TenantDomains,
            );
            let _ = site_plugins::reload(&db).await;
        });
    }
    let created = trovato_kernel::services::tenant_service::create_site(
        &app.db,
        label,
        &machine,
        owner,
        Some(BASE_DOMAIN),
        Some(NETWORK_HOST),
        None,
    )
    .await
    .expect("create site");
    let host = created.primary_domain.expect("a primary domain");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while app.state.tenant_domains().lookup(&host).map(|t| t.id) != Some(created.tenant.id) {
        assert!(
            std::time::Instant::now() < deadline,
            "{host} never routed to its site"
        );
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    (machine, created.tenant.id, host)
}

/// An account that owns the test's sites, removed when the test ends.
async fn owner(app: &TestApp) -> Uuid {
    let name = format!("bg61_owner_{}", suffix());
    app.create_test_user(
        &name,
        PASSWORD,
        &format!("{name}@bg61-book-import-test.invalid"),
    )
    .await;
    let id = common::user_id_of(app, &name).await;
    let db = app.db.clone();
    defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM users WHERE id = $1")
            .bind(id)
            .execute(&db)
            .await;
    });
    id
}

/// Two sites, the plugin enabled on the first only.
struct World {
    app: &'static TestApp,
    one: Scope,
    two: Scope,
    one_machine: String,
    host_one: String,
}

async fn world() -> World {
    let app = app();
    common::hold_until_cleanup(PLUGIN_TURN.lock().await);
    // The gate runs two processes of this binary on one database: the plugin's
    // catalogue rows and the sites' plugin snapshot are shared between them.
    common::hold_across_processes(&app.db, CATALOGUE_LOCK).await;
    catalogue(app).await;
    let owner = owner(app).await;
    let (one_machine, one, host_one) = seed_site(app, "bg61-one", owner).await;
    let (_, two, _) = seed_site(app, "bg61-two", owner).await;
    site_plugins::set_for_site(&app.db, &one_machine, PLUGIN, true)
        .await
        .expect("the plugin on site one");
    let scope = |tenant| Scope {
        tenant,
        network_host: false,
    };
    World {
        app,
        one: scope(one),
        two: scope(two),
        one_machine,
        host_one,
    }
}

/// Remove `items`, and the outline rows naming them, when the test ends.
fn forget(app: &TestApp, items: &[Uuid]) {
    let (pool, items) = (app.db.clone(), items.to_vec());
    defer_cleanup(move || async move {
        for id in &items {
            for sql in [
                "DELETE FROM book_page WHERE item_id = $1 OR book_id = $1",
                "DELETE FROM url_alias WHERE source = '/item/' || $1::text",
                "UPDATE item SET current_revision_id = NULL WHERE id = $1",
                "DELETE FROM item_revision WHERE item_id = $1",
                "DELETE FROM item WHERE id = $1",
            ] {
                let _ = sqlx::query(sql).bind(id).execute(&pool).await;
            }
        }
    });
}

fn text(lines: &[Value]) -> String {
    lines.iter().map(|l| format!("{l}\n")).collect()
}

fn item_line(id: Uuid, title: &str) -> Value {
    json!({
        "type": "item", "id": id, "item_type": "page", "title": title,
        "author_id": Uuid::nil(), "created": Y2014, "changed": Y2016,
        "fields": {"body": {"value": format!("<p>{title}</p>"), "format": "filtered_html"}}
    })
}

fn book_line(item: Uuid, book: Uuid, parent: Option<Uuid>, weight: i32) -> Value {
    json!({"type": "book_page", "item": item, "book": book, "parent": parent, "weight": weight})
}

/// `trovato import --site`, in process: the file read inside the site's scope.
async fn run_import(app: &TestApp, scope: Scope, lines: &[Value]) -> anyhow::Result<ImportReport> {
    tenant_scope::scope(
        scope,
        import::import(&app.state, text(lines).as_bytes(), false),
    )
    .await
}

/// The outline of the nine pages: a root, three parts, two sections under the
/// first part, one under the second, two under the third.
struct Outline {
    ids: [Uuid; 9],
}

impl Outline {
    fn new(app: &TestApp) -> Self {
        let ids = std::array::from_fn(|_| Uuid::now_v7());
        forget(app, &ids);
        Self { ids }
    }

    fn root(&self) -> Uuid {
        self.ids[0]
    }

    /// `(item, parent, weight)` for each page, in file order. Reading order:
    /// root, A, A1, A2, B, B1, C, C1, C2.
    fn pages(&self) -> Vec<(Uuid, Option<Uuid>, i32)> {
        let i = &self.ids;
        vec![
            (i[0], None, 0),
            (i[1], Some(i[0]), 0),
            (i[2], Some(i[0]), 10),
            (i[3], Some(i[0]), 20),
            (i[4], Some(i[1]), 0),
            (i[5], Some(i[1]), 10),
            (i[6], Some(i[2]), 0),
            (i[7], Some(i[3]), 0),
            (i[8], Some(i[3]), 10),
        ]
    }

    const TITLES: [&'static str; 9] = [
        "Handbook",
        "Part A",
        "Part B",
        "Part C",
        "Section A1",
        "Section A2",
        "Section B1",
        "Section C1",
        "Section C2",
    ];

    /// The file: nine items, then nine `book_page` records.
    fn file(&self) -> Vec<Value> {
        let mut lines: Vec<Value> = self
            .ids
            .iter()
            .zip(Self::TITLES)
            .map(|(id, title)| item_line(*id, title))
            .collect();
        lines.extend(
            self.pages()
                .into_iter()
                .map(|(item, parent, weight)| book_line(item, self.root(), parent, weight)),
        );
        lines
    }
}

async fn page_html(app: &TestApp, host: &str, item: Uuid) -> (StatusCode, String) {
    let response = app
        .request(
            Request::get(format!("/item/{item}"))
                .header(header::HOST, host)
                .header("accept", "text/html")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 8 * 1024 * 1024)
        .await
        .expect("read body");
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

/// The target item of the link with `rel`, if the page has one.
fn link(html: &str, rel: &str) -> Option<Uuid> {
    let pos = html.find(&format!("rel=\"{rel}\""))?;
    let start = html[pos..].find("href=\"/item/")? + pos + "href=\"/item/".len();
    let end = html[start..].find('"')? + start;
    html[start..end].parse().ok()
}

/// The pages reached by following "next" from `from`.
async fn reading_order(app: &TestApp, host: &str, from: Uuid) -> Vec<Uuid> {
    let mut seen = vec![from];
    for _ in 0..30 {
        let (status, html) = page_html(app, host, *seen.last().unwrap()).await;
        assert_eq!(status, StatusCode::OK, "the page must render: {html}");
        assert!(html.contains("book-nav"), "no outline navigation: {html}");
        let Some(next) = link(&html, "next") else {
            break;
        };
        assert!(!seen.contains(&next), "next revisited a page: {seen:?}");
        seen.push(next);
    }
    seen
}

/// The stored outline: `(item, book, parent, weight)` for `items`.
async fn stored(app: &TestApp, items: &[Uuid]) -> Vec<(Uuid, Uuid, Option<Uuid>, i32)> {
    sqlx::query_as(
        "SELECT item_id, book_id, parent_item_id, weight FROM book_page \
         WHERE item_id = ANY($1) ORDER BY item_id",
    )
    .bind(items)
    .fetch_all(&app.db)
    .await
    .unwrap()
}

fn order_of(outline: &Outline, indexes: &[usize]) -> Vec<Uuid> {
    indexes.iter().map(|i| outline.ids[*i]).collect()
}

/// Nine items and nine `book_page` records, imported with `--site one`: nine
/// outline rows created; a page on the site's host shows its parent, its
/// children, the previous and the next page. The same file again changes
/// nothing, and one changed weight is one update, with the order following.
#[test]
fn an_outline_imports_shows_its_navigation_and_a_rerun_changes_nothing() {
    run_test(async {
        let w = world().await;
        let outline = Outline::new(w.app);
        let file = outline.file();

        let report = run_import(w.app, w.one, &file).await.expect("import");
        assert_eq!(report.of("item").created, 9);
        let pages = report.of("book_page");
        assert_eq!(
            (pages.created, pages.updated, pages.unchanged, pages.deleted),
            (9, 0, 0, 0),
            "{report:?}"
        );
        assert!(
            report
                .lines()
                .iter()
                .any(|l| l.contains("book_page: 9 created")),
            "the summary names the kind: {:?}",
            report.lines()
        );

        // The page of part A: the previous is the root, the next its first
        // section, the up link the root, and the tree lists its children.
        let (status, html) = page_html(w.app, &w.host_one, outline.ids[1]).await;
        assert_eq!(status, StatusCode::OK, "{html}");
        assert_eq!(link(&html, "prev"), Some(outline.ids[0]), "{html}");
        assert_eq!(link(&html, "up"), Some(outline.ids[0]));
        assert_eq!(link(&html, "next"), Some(outline.ids[4]));
        for child in ["Section A1", "Section A2"] {
            assert!(html.contains(child), "the tree lists {child}: {html}");
        }
        assert_eq!(
            reading_order(w.app, &w.host_one, outline.root()).await,
            order_of(&outline, &[0, 1, 4, 5, 2, 6, 3, 7, 8])
        );

        let again = run_import(w.app, w.one, &file).await.expect("rerun");
        assert_eq!(again.changes(), 0, "{again:?}");
        assert_eq!(again.of("book_page").unchanged, 9);

        // Part B moves after part C.
        let mut moved = file.clone();
        moved[9 + 2] = book_line(outline.ids[2], outline.root(), Some(outline.root()), 30);
        let changed = run_import(w.app, w.one, &moved).await.expect("move");
        assert_eq!(changed.changes(), 1, "{changed:?}");
        assert_eq!(changed.of("book_page").updated, 1);
        assert_eq!(changed.of("book_page").unchanged, 8);
        assert_eq!(
            reading_order(w.app, &w.host_one, outline.root()).await,
            order_of(&outline, &[0, 1, 4, 5, 3, 7, 8, 2, 6])
        );
    });
}

/// A `delete` record for a page reparents its children, as removing a page in
/// the book's own screen does, whether it names the item or only its place in
/// the outline.
#[test]
fn deleting_a_page_reparents_its_children() {
    run_test(async {
        let w = world().await;
        let outline = Outline::new(w.app);
        let [root, a, _, c, a1, a2, _, c1, c2] = outline.ids;
        run_import(w.app, w.one, &outline.file())
            .await
            .expect("import");

        // The item of a part: its two sections go to the root.
        let gone = run_import(
            w.app,
            w.one,
            &[json!({"type": "delete", "kind": "item", "id": a})],
        )
        .await
        .expect("delete the item");
        assert_eq!(gone.of("item").deleted, 1, "{gone:?}");
        let rows = stored(w.app, &[a, a1, a2]).await;
        assert_eq!(
            rows.iter().map(|r| (r.0, r.2)).collect::<Vec<_>>(),
            {
                let mut want = vec![(a1, Some(root)), (a2, Some(root))];
                want.sort();
                want
            },
            "the item's own place is gone, its children went up: {rows:?}"
        );

        // Only the place of another part: the item stays.
        let gone = run_import(
            w.app,
            w.one,
            &[json!({"type": "delete", "kind": "book_page", "id": c})],
        )
        .await
        .expect("delete the place");
        assert_eq!(gone.of("book_page").deleted, 1, "{gone:?}");
        let rows = stored(w.app, &[c, c1, c2]).await;
        assert_eq!(
            rows.iter().map(|r| (r.0, r.2)).collect::<Vec<_>>(),
            {
                let mut want = vec![(c1, Some(root)), (c2, Some(root))];
                want.sort();
                want
            },
            "the place is gone and both children went up: {rows:?}"
        );
        let item_left: Option<i32> = sqlx::query_scalar("SELECT 1 FROM item WHERE id = $1")
            .bind(c)
            .fetch_optional(&w.app.db)
            .await
            .unwrap();
        assert!(item_left.is_some(), "the item stays");

        // Again: nothing stored, nothing changed.
        let again = run_import(
            w.app,
            w.one,
            &[json!({"type": "delete", "kind": "book_page", "id": c})],
        )
        .await
        .expect("delete again");
        assert_eq!(again.of("book_page").unchanged, 1, "{again:?}");
    });
}

/// Every refusal names its line and writes nothing, not even the items
/// before it in the file.
#[test]
fn a_bad_outline_is_refused_by_line_and_nothing_is_written() {
    run_test(async {
        let w = world().await;
        let (root, x, y, z) = (
            Uuid::now_v7(),
            Uuid::now_v7(),
            Uuid::now_v7(),
            Uuid::now_v7(),
        );
        forget(w.app, &[root, x, y, z]);
        let stranger = Uuid::now_v7();
        forget(w.app, &[stranger]);
        // An item of site two.
        run_import(w.app, w.two, &[item_line(stranger, "Elsewhere")])
            .await
            .expect("an item on site two");
        let items = || {
            vec![
                item_line(root, "Refused root"),
                item_line(x, "Refused x"),
                item_line(y, "Refused y"),
            ]
        };
        let nothing_written = || async {
            let written: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM item WHERE id = ANY($1)")
                .bind([root, x, y])
                .fetch_one(&w.app.db)
                .await
                .unwrap();
            let rows = stored(w.app, &[root, x, y]).await;
            assert_eq!((written, rows.len()), (0, 0), "something was written");
        };
        let refused =
            |what: &str, result: anyhow::Result<ImportReport>, line: usize, words: &str| {
                let message = format!("{:#}", result.expect_err(what));
                assert!(
                    message.contains(&format!("line {line}:")),
                    "{what}: names line {line}: {message}"
                );
                assert!(message.contains(words), "{what}: says '{words}': {message}");
            };

        // The parent is an item of another site.
        let mut file = items();
        file.push(book_line(root, root, None, 0));
        file.push(book_line(x, root, Some(stranger), 0));
        refused(
            "a parent on another site",
            run_import(w.app, w.one, &file).await,
            5,
            "another site",
        );
        nothing_written().await;

        // A cycle: x under y and y under x, both in the root's book.
        let mut file = items();
        file.push(book_line(root, root, None, 0));
        file.push(book_line(x, root, Some(y), 0));
        file.push(book_line(y, root, Some(x), 0));
        refused("a cycle", run_import(w.app, w.one, &file).await, 5, "cycle");
        nothing_written().await;

        // An item the file never gives and the site does not hold.
        let mut file = items();
        file.push(book_line(root, root, None, 0));
        file.push(book_line(z, root, Some(root), 0));
        refused(
            "an unknown item",
            run_import(w.app, w.one, &file).await,
            5,
            "not an item",
        );
        nothing_written().await;

        // A book whose root is not in the outline.
        let mut file = items();
        file.push(book_line(x, root, Some(root), 0));
        refused(
            "a book with no root",
            run_import(w.app, w.one, &file).await,
            4,
            "root",
        );
        nothing_written().await;

        // The plugin is off on site two.
        let mut file = items();
        file.push(book_line(root, root, None, 0));
        refused(
            "the plugin off",
            run_import(w.app, w.two, &file).await,
            4,
            "trovato_book is not enabled",
        );
        nothing_written().await;
    });
}

/// `trovato export books --site` writes each page's item and then its
/// `book_page` record; the file imports again into the same site as no
/// change, and, once the pages have moved off the site, into another site
/// as the same outline.
#[test]
fn an_exported_outline_imports_again_as_the_same_outline() {
    run_test(async {
        let w = world().await;
        let outline = Outline::new(w.app);
        run_import(w.app, w.one, &outline.file())
            .await
            .expect("import");
        let before = stored(w.app, &outline.ids).await;
        assert_eq!(before.len(), 9);

        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().to_path_buf();
        let file = dir.join("books.ndjson");
        let ran = trovato(
            &dir,
            &["export", "books", "--site", &w.one_machine, "-o"],
            &file,
        )
        .await;
        assert!(ran.0, "export failed: {}", ran.1);
        let exported: Vec<Value> = std::fs::read_to_string(&file)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        let position = |kind: &str, id: Uuid| {
            exported
                .iter()
                .position(|r| r["type"] == kind && (r["id"] == json!(id) || r["item"] == json!(id)))
                .unwrap_or_else(|| panic!("no {kind} record for {id}: {exported:?}"))
        };
        for id in outline.ids {
            assert!(
                position("item", id) < position("book_page", id),
                "an item comes before its place"
            );
        }
        assert_eq!(
            exported.iter().filter(|r| r["type"] == "book_page").count(),
            9
        );

        // The same site: nothing to change.
        let lines = exported.clone();
        let same = run_import(w.app, w.one, &lines).await.expect("reimport");
        assert_eq!(same.changes(), 0, "{same:?}");
        assert_eq!(same.of("book_page").unchanged, 9);

        // Moved: off site one (outline root last, so every delete is of an
        // item whose children are gone), and into site two, where the
        // plugin is enabled too.
        let two_machine: String =
            sqlx::query_scalar("SELECT machine_name FROM tenant WHERE id = $1")
                .bind(w.two.tenant)
                .fetch_one(&w.app.db)
                .await
                .unwrap();
        site_plugins::set_for_site(&w.app.db, &two_machine, PLUGIN, true)
            .await
            .expect("the plugin on site two");
        let deletes: Vec<Value> = outline
            .ids
            .iter()
            .rev()
            .map(|id| json!({"type": "delete", "kind": "item", "id": id}))
            .collect();
        run_import(w.app, w.one, &deletes).await.expect("move off");
        assert!(stored(w.app, &outline.ids).await.is_empty());

        let moved = run_import(w.app, w.two, &lines).await.expect("move in");
        assert_eq!(moved.of("book_page").created, 9, "{moved:?}");
        assert_eq!(stored(w.app, &outline.ids).await, before);
    });
}

/// `trovato <args> <output>`, with the clean environment the other command
/// tests use: whether it succeeded, and what it said.
async fn trovato(
    work: &std::path::Path,
    args: &[&str],
    output: &std::path::Path,
) -> (bool, String) {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let out = Command::new(env!("CARGO_BIN_EXE_trovato"))
        .env_clear()
        .current_dir(work)
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("DATABASE_URL", database_url())
        .env("REDIS_URL", trovato_test_utils::env::redis_url())
        .env("DATABASE_MAX_CONNECTIONS", "5")
        .env("RUST_LOG", "warn")
        .env("TEMPLATES_DIR", root.join("templates"))
        .env("STATIC_DIR", root.join("static"))
        .env("UPLOADS_DIR", work.join("uploads"))
        .env("THEMES_DIR", work.join("themes"))
        .env("COOKIE_SECURE", "never")
        .env("TENANT_RESOLUTION_METHOD", "host")
        .env("NETWORK_HOST", NETWORK_HOST)
        .env("BASE_DOMAIN", BASE_DOMAIN)
        .args(args)
        .arg(output)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .output()
        .await
        .expect("run trovato");
    (
        out.status.success(),
        format!(
            "{}\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        ),
    )
}

/// A page with no parent in a book it does not root is a top level page, as
/// the place screen writes one: it imports, and exports and imports again as
/// no change. A later record that removes the book's root, taking pages this
/// file placed with it, is refused at the line of the page it erased.
#[test]
fn a_top_level_page_imports_and_a_later_removal_of_its_book_is_refused() {
    run_test(async {
        let w = world().await;
        let (root, top, extra) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
        forget(w.app, &[root, top, extra]);
        let mut file = vec![
            item_line(root, "Book root"),
            item_line(top, "Top level page"),
            book_line(root, root, None, 0),
            book_line(top, root, None, 5),
        ];
        let report = run_import(w.app, w.one, &file).await.expect("import");
        assert_eq!(report.of("book_page").created, 2, "{report:?}");
        let again = run_import(w.app, w.one, &file).await.expect("rerun");
        assert_eq!(again.changes(), 0, "{again:?}");

        // A new page in the existing book, then the book's root removed.
        file = vec![
            item_line(extra, "Placed, then erased"),
            book_line(extra, root, Some(root), 1),
            json!({"type": "delete", "kind": "book_page", "id": root}),
        ];
        let message = format!("{:#}", run_import(w.app, w.one, &file).await.unwrap_err());
        assert!(
            message.contains("line 2:"),
            "names the placement: {message}"
        );
        assert_eq!(stored(w.app, &[extra]).await.len(), 0);
        assert_eq!(stored(w.app, &[root, top]).await.len(), 2);
    });
}

/// Export writes only pages whose book root and parent it also writes: a
/// page under a parent that is no longer an item is left out, not named by a
/// parent the file does not carry.
#[test]
fn an_export_leaves_out_a_page_whose_parent_is_gone() {
    run_test(async {
        let w = world().await;
        let (root, gone, orphan) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
        forget(w.app, &[root, gone, orphan]);
        run_import(
            w.app,
            w.one,
            &[
                item_line(root, "Kept root"),
                item_line(gone, "Soon gone"),
                item_line(orphan, "Under the gone"),
                book_line(root, root, None, 0),
                book_line(gone, root, Some(root), 0),
                book_line(orphan, root, Some(gone), 0),
            ],
        )
        .await
        .expect("import");
        // An ordinary item delete leaves the outline row behind.
        for sql in [
            "UPDATE item SET current_revision_id = NULL WHERE id = $1",
            "DELETE FROM item_revision WHERE item_id = $1",
            "DELETE FROM item WHERE id = $1",
        ] {
            sqlx::query(sql)
                .bind(gone)
                .execute(&w.app.db)
                .await
                .unwrap();
        }

        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().to_path_buf();
        let file = dir.join("books.ndjson");
        let ran = trovato(
            &dir,
            &["export", "books", "--site", &w.one_machine, "-o"],
            &file,
        )
        .await;
        assert!(ran.0, "export failed: {}", ran.1);
        let exported: Vec<Value> = std::fs::read_to_string(&file)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        let pages: Vec<&Value> = exported
            .iter()
            .filter(|r| r["type"] == "book_page")
            .collect();
        assert_eq!(pages.len(), 1, "{exported:?}");
        assert_eq!(pages[0]["item"], json!(root));
        assert!(exported.iter().all(|r| r["id"] != json!(orphan)));
    });
}

/// An outline holds items. A translation is the words of one, and is no page, no
/// book and no parent of its own.
#[test]
fn a_translation_has_no_place_in_an_outline() {
    run_test(async {
        let w = world().await;
        sqlx::query(
            "INSERT INTO language (id, label) VALUES ('it', 'Italian') ON CONFLICT DO NOTHING",
        )
        .execute(&w.app.db)
        .await
        .unwrap();
        w.app.state.reload_languages().await.unwrap();
        let [root, page, words] = std::array::from_fn(|_| Uuid::now_v7());
        forget(w.app, &[words, root, page]);
        let file = [
            item_line(root, "Handbook"),
            item_line(page, "Part A"),
            json!({"type": "translation", "id": words, "item_id": page, "language": "it",
                   "title": "Parte A", "author_id": Uuid::nil(), "created": Y2014,
                   "changed": Y2016}),
            book_line(root, root, None, 0),
        ];
        run_import(w.app, w.one, &file).await.expect("import");
        for (what, line) in [
            ("item", book_line(words, root, None, 0)),
            ("book", book_line(page, words, None, 0)),
            ("parent", book_line(page, root, Some(words), 0)),
        ] {
            let refused = run_import(w.app, w.one, &[line]).await.expect_err(what);
            let refused = format!("{refused:#}");
            let why = format!("line 1: {what} {words} is a translation");
            assert!(refused.contains(&why), "{refused}");
        }
        assert_eq!(
            stored(w.app, &[root, page, words]).await,
            [(root, root, None, 0)]
        );
    });
}
