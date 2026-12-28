#![allow(clippy::unwrap_used, clippy::expect_used)]
//! B366: a plugin's name is checked, belongs to one plugin and is never the
//! kernel's.
//!
//! The rules are tested where plugins are found (`discover_plugins`), then as
//! an operator meets them: the command line, a starting server, the plugin
//! admin page, and an uninstall.
//!
//! Requires Postgres and Redis.

mod common;

use std::path::{Path, PathBuf};
use std::process::Stdio;

use axum::body::Body;
use axum::http::Request;
use common::{TestApp, run_test};
use trovato_kernel::plugin::{PluginRuntime, lifecycle};
use trovato_test_utils::ScratchDb;

/// A module with nothing in it, which compiles.
const EMPTY_WASM: &[u8] = b"\0asm\x01\0\0\0";

/// Write a plugin into `root/dir`: the manifest `file`.info.toml declaring
/// `name`, at `version`, with `rest` after it, and an empty module.
fn write(root: &Path, dir: &str, file: &str, name: &str, version: &str, rest: &str) {
    let dir = root.join(dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join(format!("{file}.info.toml")),
        format!(
            "name = \"{name}\"\ndescription = \"names probe\"\nversion = \"{version}\"\n\
             default_enabled = false\n{rest}"
        ),
    )
    .unwrap();
    std::fs::write(dir.join(format!("{name}.wasm")), EMPTY_WASM).unwrap();
}

/// [`write`] with every name the same, as it should be.
fn plugin(root: &Path, name: &str, version: &str) {
    write(root, name, name, name, version, "");
}

/// Two empty plugins directories: the bundled one and a site's.
struct Dirs {
    _root: tempfile::TempDir,
    bundled: PathBuf,
    site: PathBuf,
}

fn dirs() -> Dirs {
    let root = tempfile::tempdir().unwrap();
    // Without a link on the way (macOS's /var), so paths compare as written.
    let base = root.path().canonicalize().unwrap();
    let (bundled, site) = (base.join("bundled"), base.join("site"));
    std::fs::create_dir_all(&bundled).unwrap();
    std::fs::create_dir_all(&site).unwrap();
    Dirs {
        _root: root,
        bundled,
        site,
    }
}

impl Dirs {
    /// The names found on the path, sorted.
    async fn found(&self) -> Vec<String> {
        found(&[self.bundled.clone(), self.site.clone()]).await
    }
}

async fn found(path: &[PathBuf]) -> Vec<String> {
    let mut names: Vec<String> = PluginRuntime::discover_plugins(path)
        .await
        .into_keys()
        .collect();
    names.sort();
    names
}

/// Rule 1: `[a-z][a-z0-9_]{1,39}`.
#[tokio::test]
async fn a_name_has_the_shape_of_a_name() {
    let d = dirs();
    let (forty, longer) = ("a".repeat(40), "b".repeat(41));
    for good in ["ab", "goose2", "a_b_1", forty.as_str()] {
        plugin(&d.site, good, "1.0.0");
    }
    for bad in [
        "a",
        "Upper",
        "camelCase",
        "1st",
        "with-dash",
        "with.dot",
        "with space",
        "caff\u{e8}",
        longer.as_str(),
    ] {
        plugin(&d.site, bad, "1.0.0");
    }
    let mut good = vec!["ab", "goose2", "a_b_1", forty.as_str()];
    good.sort_unstable();
    assert_eq!(d.found().await, good);
}

/// Rule 1: the directory, the manifest file and the name inside agree.
#[tokio::test]
async fn the_directory_the_file_and_the_name_are_one_name() {
    let d = dirs();
    plugin(&d.site, "agrees", "1.0.0");
    write(&d.site, "folder", "folder", "other_name", "1.0.0", "");
    write(&d.site, "named_ok", "file_not", "named_ok", "1.0.0", "");
    write(&d.site, "holder", "inside", "inside", "1.0.0", "");
    assert_eq!(d.found().await, ["agrees"]);
}

/// A directory or a file that differs from the name only in case is another
/// name, also on a file system that does not tell the two apart.
#[tokio::test]
async fn case_is_part_of_the_name() {
    let d = dirs();
    write(&d.site, "Notes", "notes", "notes", "1.0.0", "");
    write(&d.site, "diary", "Diary", "diary", "1.0.0", "");
    write(
        &d.bundled,
        "Trovato_blog",
        "trovato_blog",
        "trovato_blog",
        "1.0.0",
        "",
    );
    assert_eq!(d.found().await, Vec::<String>::new());
}

/// Rule 2: a name the kernel uses for itself is nobody's, in the bundled
/// directory either.
#[tokio::test]
async fn the_kernels_own_names_are_refused() {
    let d = dirs();
    for name in [
        "kernel",
        "core",
        "system",
        "admin",
        "_private",
        "__kernel_batch",
        "__kernel_gather_export",
        "__kernel_comment_delete",
        "kernel_chat",
        "kernel_semantic_search",
        "kernel_anything",
        "translate",
        "trovato",
    ] {
        plugin(&d.bundled, name, "1.0.0");
        plugin(&d.site, name, "1.0.0");
    }
    plugin(&d.site, "kernels", "1.0.0");
    assert_eq!(d.found().await, ["kernels"]);
}

/// Rule 3: `trovato_` and `test_` load from the first directory only, and so
/// does a plugin the kernel gives a table to without such a name.
#[tokio::test]
async fn a_bundled_name_loads_from_the_bundled_directory_only() {
    let d = dirs();
    plugin(&d.bundled, "trovato_here", "1.0.0");
    plugin(&d.bundled, "test_here", "1.0.0");
    for name in ["trovato_there", "test_there", "ritrovo_importer", "free"] {
        plugin(&d.site, name, "1.0.0");
    }
    assert_eq!(d.found().await, ["free", "test_here", "trovato_here"]);

    // The first directory listed is the bundled one, whether or not it exists:
    // a missing one does not make the next one bundled.
    let missing = d.bundled.join("missing");
    assert_eq!(found(&[missing, d.site.clone()]).await, ["free"]);
}

/// Rule 4: two plugins with one name are both refused.
#[tokio::test]
async fn two_plugins_with_one_name_are_both_refused() {
    let d = dirs();
    plugin(&d.bundled, "shared", "1.0.0");
    plugin(&d.site, "shared", "9.9.9");
    plugin(&d.bundled, "trovato_shared", "1.0.0");
    plugin(&d.site, "trovato_shared", "9.9.9");
    // A copy that does not parse still holds the name.
    plugin(&d.bundled, "half", "1.0.0");
    plugin(&d.site, "half", "1.0.0");
    std::fs::write(d.site.join("half/half.info.toml"), "name = ").unwrap();
    plugin(&d.site, "alone", "1.0.0");
    assert_eq!(d.found().await, ["alone"]);
}

/// The same directory reached twice is one plugin; a link under another name
/// gives nothing that name.
#[cfg(unix)]
#[tokio::test]
async fn a_link_is_judged_by_where_and_what_it_is() {
    use std::os::unix::fs::symlink;
    let d = dirs();
    plugin(&d.bundled, "linked", "1.0.0");
    symlink(d.bundled.join("linked"), d.site.join("linked")).unwrap();
    plugin(&d.site, "trovato_elsewhere", "1.0.0");
    symlink(d.site.join("trovato_elsewhere"), d.site.join("alias")).unwrap();
    assert_eq!(d.found().await, ["linked"], "one plugin, listed twice");
    assert_eq!(
        found(&[d.bundled.clone(), d.bundled.clone()]).await,
        ["linked"],
        "one directory, listed twice"
    );

    // A link in the bundled directory is the operator's own choice there.
    let e = dirs();
    plugin(&e.site, "trovato_linked", "1.0.0");
    symlink(
        e.site.join("trovato_linked"),
        e.bundled.join("trovato_linked"),
    )
    .unwrap();
    assert_eq!(
        found(std::slice::from_ref(&e.bundled)).await,
        ["trovato_linked"]
    );
}

// --- The command line ---

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// `trovato <args>` with the two directories on the path and nothing of this
/// process's environment: whether it succeeded, and all it printed.
async fn trovato(db_url: &str, d: &Dirs, overrides: Option<&str>, args: &[&str]) -> (bool, String) {
    let mut path = d.bundled.clone().into_os_string();
    path.push(":");
    path.push(&d.site);
    let mut cmd = tokio::process::Command::new(env!("CARGO_BIN_EXE_trovato"));
    cmd.args(args)
        .env_clear()
        .current_dir(&d.site)
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("DATABASE_URL", db_url)
        .env("REDIS_URL", trovato_test_utils::env::redis_url())
        .env("DATABASE_MAX_CONNECTIONS", "5")
        .env("RUST_LOG", "off")
        .env("TEMPLATES_DIR", repo_root().join("templates"))
        .env("STATIC_DIR", repo_root().join("static"))
        .env("UPLOADS_DIR", d.site.join("uploads"))
        .env("PLUGINS_DIR", path)
        .env("COOKIE_SECURE", "never")
        .stdin(Stdio::null())
        .kill_on_drop(true);
    if let Some(overrides) = overrides {
        cmd.env("PLUGIN_OVERRIDES", overrides);
    }
    let out = cmd.output().await.expect("run trovato");
    (
        out.status.success(),
        format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        ),
    )
}

async fn scratch(label: &str) -> ScratchDb {
    trovato_kernel::tls::install_crypto_provider();
    common::migrated_db::migrated_scratch_db(label).await
}

/// A site's directory with one plugin for each rule, and good ones beside it.
fn one_of_each() -> Dirs {
    let d = dirs();
    plugin(&d.bundled, "sound", "1.0.0");
    plugin(&d.bundled, "twice", "1.0.0");
    plugin(&d.site, "twice", "9.9.9");
    plugin(&d.site, "trovato_mine", "9.9.9");
    plugin(&d.site, "system", "1.0.0");
    write(&d.site, "folder", "folder", "inside", "1.0.0", "");
    d
}

/// `plugin list` prints what was refused, why, and both paths of a duplicate;
/// `PLUGIN_OVERRIDES` lets a listed name load, the later directory winning.
#[tokio::test(flavor = "multi_thread")]
async fn plugin_list_says_what_was_refused_and_overrides_allow_it() {
    let db = scratch("b366_list").await;
    let d = one_of_each();
    let (ok, out) = trovato(&db.url(), &d, None, &["plugin", "list"]).await;
    assert!(ok, "{out}");
    assert!(out.contains("sound"), "{out}");
    assert!(!out.contains("9.9.9"), "no refused copy is listed: {out}");
    for path in [
        d.bundled.join("twice"),
        d.site.join("twice"),
        d.site.join("trovato_mine"),
        d.site.join("system"),
        d.site.join("folder"),
    ] {
        assert!(out.contains(&path.display().to_string()), "{path:?}: {out}");
    }
    assert!(out.contains("PLUGIN_OVERRIDES"), "says what to do: {out}");

    // Allowed, and only what is listed; a kernel name never.
    let (ok, out) = trovato(
        &db.url(),
        &d,
        Some("twice, trovato_mine,system,folder"),
        &["plugin", "list"],
    )
    .await;
    assert!(ok, "{out}");
    let row = |name: &str| {
        out.lines()
            .find(|l| l.split_whitespace().next() == Some(name))
            .unwrap_or_else(|| panic!("no row for {name}: {out}"))
            .to_string()
    };
    assert!(row("twice").contains("9.9.9"), "the later directory: {out}");
    assert!(row("trovato_mine").contains("9.9.9"), "{out}");
    assert!(out.contains(&d.site.join("system").display().to_string()));
    assert!(out.contains(&d.site.join("folder").display().to_string()));
}

/// A configuration set that enables a refused plugin is refused with the
/// reason, not with "not on disk".
#[tokio::test(flavor = "multi_thread")]
async fn a_config_import_says_why_a_plugin_is_refused() {
    let db = scratch("b366_import").await;
    let d = one_of_each();
    let set = tempfile::tempdir().unwrap();
    for (name, enabled) in [("twice", true), ("absent", true), ("folder", false)] {
        std::fs::write(
            set.path().join(format!("plugin_status.{name}.yml")),
            format!("name: {name}\nenabled: {enabled}\n"),
        )
        .unwrap();
    }
    let args = ["config", "import", set.path().to_str().unwrap()];
    let (ok, out) = trovato(&db.url(), &d, None, &args).await;
    assert!(!ok, "{out}");
    for path in [d.bundled.join("twice"), d.site.join("twice")] {
        assert!(out.contains(&path.display().to_string()), "{out}");
    }
    assert!(out.contains("plugin 'absent' is not on disk here"), "{out}");
    assert!(!out.contains("plugin 'twice' is not on disk"), "{out}");
}

/// `plugin check` answers from the two settings alone: no database, no Redis.
#[tokio::test(flavor = "multi_thread")]
async fn plugin_check_needs_no_database() {
    let d = one_of_each();
    let nowhere = "postgres://nobody@127.0.0.1:1/none";
    let (ok, out) = trovato(nowhere, &d, None, &["plugin", "check"]).await;
    assert!(!ok, "a refusal fails the command: {out}");
    for path in [d.bundled.join("twice"), d.site.join("twice")] {
        assert!(out.contains(&path.display().to_string()), "{path:?}: {out}");
    }
    assert!(out.contains("trovato_mine"), "{out}");

    for gone in ["system", "folder"] {
        std::fs::remove_dir_all(d.site.join(gone)).unwrap();
    }
    let (ok, out) = trovato(
        nowhere,
        &d,
        Some("twice,trovato_mine"),
        &["plugin", "check"],
    )
    .await;
    assert!(ok, "everything loads now: {out}");
}

/// Installing, enabling or migrating a refused plugin says why, and changes
/// nothing.
#[tokio::test(flavor = "multi_thread")]
async fn a_refused_plugin_is_not_installed_enabled_or_migrated() {
    let db = scratch("b366_verbs").await;
    let d = dirs();
    let files = "[migrations]\nfiles = [\"m.sql\"]\n";
    for root in [&d.bundled, &d.site] {
        write(root, "twice", "twice", "twice", "1.0.0", files);
        std::fs::write(
            root.join("twice/m.sql"),
            "CREATE TABLE b366_twice (id int);",
        )
        .unwrap();
    }
    sqlx::query(
        "INSERT INTO plugin_status (name, status, version, installed_at, updated_at) \
         VALUES ('twice', 0, '1.0.0', 1, 1)",
    )
    .execute(db.pool())
    .await
    .unwrap();
    for verb in ["install", "enable", "migrate"] {
        let (ok, out) = trovato(&db.url(), &d, None, &["plugin", verb, "twice"]).await;
        assert!(!ok, "{verb}: {out}");
        for root in [&d.bundled, &d.site] {
            let path = root.join("twice").display().to_string();
            assert!(out.contains(&path), "{verb} names {path}: {out}");
        }
    }
    let (ok, out) = trovato(&db.url(), &d, None, &["migrate"]).await;
    assert!(ok, "the other migrations run: {out}");
    let status: i16 = sqlx::query_scalar("SELECT status FROM plugin_status WHERE name = 'twice'")
        .fetch_one(db.pool())
        .await
        .unwrap();
    assert_eq!(status, 0, "still disabled");
    let made: bool = sqlx::query_scalar("SELECT to_regclass('b366_twice') IS NOT NULL")
        .fetch_one(db.pool())
        .await
        .unwrap();
    assert!(!made, "none of its migrations ran");
}

// --- A server ---

async fn admin_page(app: &TestApp, cookies: &str, path: &str) -> String {
    let response = app
        .request_with_cookies(Request::get(path).body(Body::empty()).unwrap(), cookies)
        .await;
    assert_eq!(response.status(), 200, "{path}");
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    String::from_utf8_lossy(&body).into_owned()
}

/// The table row `id` of a page, tags removed and entities read.
fn section(page: &str, from: &str, to: &str) -> String {
    let start = page
        .find(from)
        .unwrap_or_else(|| panic!("no {from}: {page}"));
    let end = page[start..].find(to).map_or(page.len(), |i| start + i);
    page[start..end]
        .replace("&#x2F;", "/")
        .replace("&#x27;", "'")
        .replace("&#39;", "'")
        .replace("&quot;", "\"")
}

async fn installed(app: &TestApp, name: &str, status: i16) {
    sqlx::query(
        "INSERT INTO plugin_status \
             (name, status, version, installed_at, updated_at, tap_install_called) \
         VALUES ($1, $2, '1.0.0', 1, 1, TRUE) \
         ON CONFLICT (name) DO UPDATE SET status = $2, tap_install_called = TRUE",
    )
    .bind(name)
    .bind(status)
    .execute(&app.db)
    .await
    .unwrap();
}

/// Forget `names` and drop `tables` when the test ends, however it ends.
fn forget(app: &TestApp, names: Vec<String>, tables: Vec<String>) {
    let db = app.db.clone();
    common::defer_cleanup(move || async move {
        for table in tables {
            sqlx::query(sqlx::AssertSqlSafe(format!("DROP TABLE IF EXISTS {table}")))
                .execute(&db)
                .await
                .expect("drop the probe table");
        }
        for sql in [
            "DELETE FROM plugin_migration WHERE plugin = ANY($1)",
            "DELETE FROM plugin_status WHERE name = ANY($1)",
        ] {
            sqlx::query(sql)
                .bind(&names)
                .execute(&db)
                .await
                .expect("clean up");
        }
    });
}

/// Rule 5: a plugin enabled before the upgrade and refused now stops neither
/// the server nor another plugin, keeps its status and data, and the plugin
/// page says why it did not load.
#[test]
fn a_refused_enabled_plugin_is_explained_and_loses_nothing() {
    run_test(async {
        let run = uuid::Uuid::now_v7().simple().to_string();
        let (twice, sound, table) = (
            format!("b366t_{run}"),
            format!("b366s_{run}"),
            format!("b366_data_{run}"),
        );
        let d = dirs();
        let files = "[migrations]\nfiles = [\"m.sql\"]\n";
        for root in [&d.bundled, &d.site] {
            write(root, &twice, &twice, &twice, "1.0.0", files);
            std::fs::write(
                root.join(&twice).join("m.sql"),
                format!("CREATE TABLE {table} (id int);"),
            )
            .unwrap();
        }
        plugin(&d.site, &sound, "1.0.0");
        // Never installed, so listed only among the refused.
        write(&d.site, "folder", "folder", "inside", "1.0.0", "");

        // As a server before the upgrade left them.
        let app = TestApp::with_config(|config| {
            config.plugins_dirs = vec![d.site.join("nothing_here")];
        })
        .await;
        forget(
            &app,
            vec![twice.clone(), sound.clone(), "inside".to_string()],
            vec![table.clone()],
        );
        installed(&app, &twice, 1).await;
        installed(&app, &sound, 1).await;
        sqlx::query("INSERT INTO plugin_migration VALUES ($1, 'm.sql', 1)")
            .bind(&twice)
            .execute(&app.db)
            .await
            .unwrap();
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "CREATE TABLE {table} (id int)"
        )))
        .execute(&app.db)
        .await
        .unwrap();

        let search = vec![d.bundled.clone(), d.site.clone()];
        let app = TestApp::with_config(move |config| config.plugins_dirs = search).await;
        let runtime = app.state.plugin_runtime();
        assert!(runtime.get_plugin(&twice).is_none(), "refused");
        assert!(runtime.get_plugin(&sound).is_some(), "the other loads");
        assert!(app.state.plugin_did_not_load(&twice));
        assert!(!app.state.plugin_did_not_load(&sound));

        let admin = format!("b366admin{run}");
        let cookies = app
            .create_and_login_admin(
                &admin,
                "long enough password",
                &format!("{admin}@example.com"),
            )
            .await;
        let page = admin_page(&app, &cookies, "/admin/plugins").await;
        let refused = section(&page, "id=\"plugin-refused\"", "</table>");
        for root in [&d.bundled, &d.site] {
            let path = root.join(&twice).display().to_string();
            assert!(refused.contains(&path), "names {path}: {refused}");
        }
        assert!(refused.contains("PLUGIN_OVERRIDES"), "{refused}");
        let folder = d.site.join("folder").display().to_string();
        assert!(refused.contains(&folder), "{refused}");
        let row = section(&page, &format!("id=\"plugin-{twice}\""), "</tr>");
        assert!(row.contains("Not loaded"), "{row}");
        assert!(!row.contains("Not found on disk"), "{row}");

        // Neither uninstalled nor changed.
        let (status, called): (i16, bool) =
            sqlx::query_as("SELECT status, tap_install_called FROM plugin_status WHERE name = $1")
                .bind(&twice)
                .fetch_one(&app.db)
                .await
                .unwrap();
        assert_eq!((status, called), (1, true), "still stored enabled");

        // It can be turned off; it cannot be turned on or removed while two
        // directories claim it, and its table stays.
        lifecycle::disable(&app.state, &twice)
            .await
            .expect("disables");
        for refused in [
            lifecycle::enable(&app.state, &twice).await,
            lifecycle::uninstall(&app.state, &twice).await,
        ] {
            let said = refused.expect_err("refused").to_string();
            assert!(
                said.contains(&d.site.join(&twice).display().to_string()),
                "{said}"
            );
        }
        let left: bool = sqlx::query_scalar("SELECT to_regclass($1) IS NOT NULL")
            .bind(&table)
            .fetch_one(&app.db)
            .await
            .unwrap();
        assert!(left, "its data stays");
    });
}

/// A table a refused plugin's migrations make outlives the uninstall of
/// another plugin that makes it too.
#[test]
fn a_refused_plugin_keeps_its_share_of_a_table() {
    run_test(async {
        let run = uuid::Uuid::now_v7().simple().to_string();
        let (refused, sound, shared) = (
            format!("trovato_{run}"),
            format!("b366u_{run}"),
            format!("b366_shared_{run}"),
        );
        let d = dirs();
        for name in [&refused, &sound] {
            write(
                &d.site,
                name,
                name,
                name,
                "1.0.0",
                "[migrations]\nfiles = [\"m.sql\"]\n",
            );
            std::fs::write(
                d.site.join(name).join("m.sql"),
                format!("CREATE TABLE IF NOT EXISTS {shared} (id int);"),
            )
            .unwrap();
        }
        let search = vec![d.bundled.clone(), d.site.clone()];
        let app = TestApp::with_config(move |config| config.plugins_dirs = search).await;
        forget(
            &app,
            vec![refused.clone(), sound.clone()],
            vec![shared.clone()],
        );
        for name in [&refused, &sound] {
            installed(&app, name, 0).await;
            sqlx::query("INSERT INTO plugin_migration VALUES ($1, 'm.sql', 1)")
                .bind(name)
                .execute(&app.db)
                .await
                .unwrap();
        }
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "CREATE TABLE {shared} (id int)"
        )))
        .execute(&app.db)
        .await
        .unwrap();
        lifecycle::uninstall(&app.state, &sound)
            .await
            .expect("the sound plugin uninstalls");
        let left: bool = sqlx::query_scalar("SELECT to_regclass($1) IS NOT NULL")
            .bind(&shared)
            .fetch_one(&app.db)
            .await
            .unwrap();
        assert!(left, "the refused plugin made it too");
        let said = lifecycle::uninstall(&app.state, &refused)
            .await
            .expect_err("a taken name is not uninstalled")
            .to_string();
        assert!(said.contains("PLUGIN_OVERRIDES"), "{said}");
    });
}

/// A plugin chosen for a provider slot and refused for its name stops no
/// start; one that is merely missing still does, as before.
#[test]
fn a_refused_slot_provider_does_not_stop_the_server() {
    run_test(async {
        let refused = format!("trovato_{}", uuid::Uuid::now_v7().simple());
        let d = dirs();
        write(
            &d.site,
            &refused,
            &refused,
            &refused,
            "1.0.0",
            "[slots]\nprovides = [\"file.scan\"]\n",
        );
        let start = async |plugin: String| {
            let root = common::project_root();
            let mut config = trovato_kernel::config::Config::from_env().expect("config");
            config.templates_dirs = vec![root.join("templates")];
            config.runtime.static_dirs = vec![root.join("static")];
            config.plugins_dirs = vec![d.bundled.clone(), d.site.clone()];
            config.slots = trovato_kernel::slots::SlotChoices::from_settings(|setting| {
                (setting == "SLOT_FILE_SCAN").then(|| format!("plugin:{plugin}"))
            })
            .unwrap();
            trovato_kernel::state::AppState::new(&config).await
        };
        let app = TestApp::with_config(|_| {}).await;
        forget(&app, vec![refused.clone()], Vec::new());
        installed(&app, &refused, 1).await;
        let state = start(refused.clone()).await.expect("the server starts");
        assert!(state.plugin_runtime().get_plugin(&refused).is_none());
        let missing = start("b366_missing".to_string()).await;
        assert!(missing.is_err(), "a missing provider is refused");

        // One whose name is its own and whose manifest cannot be used is, as
        // before, no provider: a slot that scans files must not be left out.
        let broken = format!("b366b_{}", uuid::Uuid::now_v7().simple());
        write(&d.site, &broken, &broken, &broken, "1.0.0", "nonsense = \n");
        forget(&app, vec![broken.clone()], Vec::new());
        installed(&app, &broken, 1).await;
        assert!(start(broken).await.is_err(), "a broken provider is refused");
    });
}
