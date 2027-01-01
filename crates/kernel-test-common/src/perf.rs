//! Performance tests: exact counts per page, not timings.
//!
//! A [`PerfSite`] is a whole site on a database of its own: a scratch
//! database, migrated, with a fixed set of plugins enabled, filled by
//! `trovato generate` with a small fixed seed, served by the real router, and
//! a Redis database number nobody else uses. [`PerfSite::visit`] loads one
//! page as one visitor with cold or warm caches and returns what the request
//! did, read from the [`RequestProfileSnapshot`] the timing layer leaves in
//! the response.
//!
//! The expected numbers live in `tests/fixtures/performance_counts/`, one
//! table per page, visitor and cache state. A change that adds or removes a
//! query, a cache call or a plugin call fails its page's test until the
//! expected number is changed in the same commit, so the change shows in
//! review as a one-line diff. To rewrite the files from what the pages do now:
//!
//! ```sh
//! TROVATO_BLESS_COUNTS=1 cargo test -p trovato-kernel --test performance_test -- --test-threads=1
//! ```
//!
//! See `docs/performance-tests.md`.

use std::collections::BTreeMap;
use std::sync::{Mutex, OnceLock};

use axum::body::{Body, to_bytes};
use axum::http::Request;
use trovato_kernel::telemetry::RequestProfileSnapshot;

use super::TestApp;

/// The plugin modules a performance site loads: the blog (its type, listing,
/// tag pages and feed), search, and the display example (the `ribbon`
/// spread a plugin adds, B478i). CI builds all three. The site sees a plugin
/// directory holding only these, so the counts do not depend on which other
/// plugin modules a machine happens to have built.
pub const SITE_PLUGINS: &[&str] = &["trovato_blog", "trovato_search", DISPLAY_EXAMPLE];

/// The plugin whose spread, look, layout and lens preset the performance
/// site measures. It is not enabled by default, and what it adds to the
/// display layer is read at startup, so the site enables it before it starts.
const DISPLAY_EXAMPLE: &str = "trovato_display_example";

/// Enabled without a module: `trovato_comments` turns on the kernel's comment
/// threads, which is all the item page needs from it (its module only
/// declares permissions and a menu entry). CI does not build its module.
const KERNEL_FEATURE_PLUGINS: &[&str] = &["trovato_comments"];

/// The password of every generated account.
pub const PASSWORD: &str = "perf-site-password-0";

/// The Redis databases performance sites may use, and flush: one for each
/// process running at once (the flake gate runs two copies of this target),
/// claimed by [`claim_redis_db`]. `cache_test` has 12.
const REDIS_DBS: [u32; 3] = [13, 14, 15];

/// The advisory locks a process holds while it uses Redis database `db` and
/// may empty it: this target's own, and the one `tenant_isolation_test`'s
/// scale measurements hold around emptying theirs (14 and 15, see its
/// `scale_redis_db_for`). Holding both, a performance site and a measurement
/// never share a database, whichever target the other process runs.
fn redis_db_locks(db: u32) -> [String; 2] {
    [
        format!("performance_site_redis_db_{db}"),
        format!("tenant_isolation_test:scale redis {db}"),
    ]
}

/// How long [`claim_redis_db`] waits for a database to come free: every one
/// held means the other processes are running performance sites or scale
/// measurements, each of which ends.
const CLAIM_WAIT: std::time::Duration = std::time::Duration::from_secs(15 * 60);

/// The connection that holds this process's claim on its Redis database, for
/// as long as the process runs: the claim is a PostgreSQL advisory lock, which
/// the server drops when the connection goes with the process.
static REDIS_CLAIM: tokio::sync::Mutex<Option<sqlx::PgConnection>> =
    tokio::sync::Mutex::const_new(None);

/// Take the first of [`REDIS_DBS`] no other process running now has, with
/// every lock of [`redis_db_locks`]: a copy of this target in the other lane,
/// or a scale measurement of `tenant_isolation_test` beside it, would
/// otherwise flush the sessions and cache generations of this one, and every
/// warm cache with them. Waits while all are held.
async fn claim_redis_db() -> u32 {
    use sqlx::Connection;

    let url = trovato_test_utils::env::database_url();
    let mut conn = sqlx::PgConnection::connect(&url)
        .await
        .expect("connect to claim a performance Redis database");
    let deadline = std::time::Instant::now() + CLAIM_WAIT;
    loop {
        for db in REDIS_DBS {
            let mut held = Vec::new();
            for lock in redis_db_locks(db) {
                let claimed: bool =
                    sqlx::query_scalar("SELECT pg_try_advisory_lock(hashtextextended($1, 0))")
                        .bind(&lock)
                        .fetch_one(&mut conn)
                        .await
                        .expect("claim a performance Redis database");
                if !claimed {
                    break;
                }
                held.push(lock);
            }
            if held.len() == redis_db_locks(db).len() {
                *REDIS_CLAIM.lock().await = Some(conn);
                return db;
            }
            for lock in held {
                sqlx::query("SELECT pg_advisory_unlock(hashtextextended($1, 0))")
                    .bind(&lock)
                    .execute(&mut conn)
                    .await
                    .expect("let go of a partly claimed Redis database");
            }
        }
        assert!(
            std::time::Instant::now() < deadline,
            "every performance Redis database ({REDIS_DBS:?}) was in use by another process \
             for {CLAIM_WAIT:?}"
        );
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    }
}

/// How often the site's watcher reads the cache generations. A server reads
/// them every 250 ms, and nearly every measured visit waits for two reads: that
/// was most of what this target took (B686). What a page costs does not depend
/// on it, since no visit is measured while a clear is on its way.
const POLL_EVERY: std::time::Duration = std::time::Duration::from_millis(20);

/// How long [`settle`] waits for the site's cache generation watcher before
/// it fails the test: a bound for a watcher that has stopped, not a guess at
/// how long a poll takes.
const SETTLE_WITHIN: std::time::Duration = std::time::Duration::from_secs(120);

/// Wait until the site has acted on every cache generation bump this process
/// sent so far ([`trovato_kernel::cache::generation::settled`]): a write's
/// bump clears the caches it names on the watcher's next poll, and a clear
/// that landed between a warm visit's warm-up and its measured request would
/// make that request read again. Event driven, so a slow runner waits longer
/// rather than measuring early, and at once when nothing was written. It waits
/// for two polls, which [`POLL_EVERY`] keeps short.
///
/// # Panics
///
/// When the watcher has not acted within two minutes.
pub async fn settle() {
    assert!(
        trovato_kernel::cache::generation::settled(SETTLE_WITHIN).await,
        "the performance site's cache generation watcher did not act on this \
         process's bumps within {SETTLE_WITHIN:?}"
    );
}

/// Wait until Gather reads by every field index the site is to have.
///
/// The site's own worker builds them in the background, and until one is ready
/// Gather reads its field another way, in a statement of its own: a listing
/// measured before then did not run the statement recorded for it. Asked of the
/// worker, not done here: two at once can fail each other's build.
async fn indexes_ready(app: &TestApp) {
    use trovato_kernel::gather::field_index::{fields_used_by_gathers, is_marked, missing};
    use trovato_kernel::gather::field_sql::FieldKind;

    let state = &app.state;
    state.reconcile_field_indexes();
    let deadline = std::time::Instant::now() + SETTLE_WITHIN;
    loop {
        let used = fields_used_by_gathers(state.gather());
        let mut waiting: Vec<String> = Vec::new();
        for of_type in state.content_types().list() {
            let (served, _) = state.gather().served(&of_type.machine_name);
            for field in &of_type.fields {
                let key = (of_type.machine_name.clone(), field.field_name.clone());
                if FieldKind::of(field).is_some()
                    && is_marked(field, used.contains(&key))
                    && !served.contains(&field.field_name)
                {
                    waiting.push(format!("{}.{}", key.0, key.1));
                }
            }
        }
        let unbuilt = missing(&app.db)
            .await
            .expect("read the performance site's field indexes");
        let failed: Vec<(String, String, Option<String>)> = sqlx::query_as(
            "SELECT item_type, field_name, error FROM item_field_index WHERE state = 'failed'",
        )
        .fetch_all(&app.db)
        .await
        .expect("read the performance site's failed field indexes");
        assert!(failed.is_empty(), "field indexes not built: {failed:?}");
        if waiting.is_empty() && unbuilt.is_empty() {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "Gather does not read by {waiting:?} within {SETTLE_WITHIN:?}; not built: {unbuilt:?}"
        );
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    // The index over a whole type may be the last one built.
    state.gather().refresh_served().await;
}

/// The expectations directory.
fn expectations_path() -> std::path::PathBuf {
    super::project_root().join("crates/kernel/tests/fixtures/performance_counts/")
}

/// Who is looking.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Visitor {
    /// No session.
    Anonymous,
    /// A signed-in member (`gen_user_1`).
    User,
    /// The signed-in administrator (`gen_admin`).
    Admin,
}

impl Visitor {
    fn key(self) -> &'static str {
        match self {
            Visitor::Anonymous => "anonymous",
            Visitor::User => "user",
            Visitor::Admin => "admin",
        }
    }
}

/// The caches' state when the measured request starts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Caches {
    /// Every in-process cache cleared and the Redis cache emptied, except the
    /// cache generation counters and the visitors' sessions.
    Cold,
    /// The same request made once just before.
    Warm,
}

impl Caches {
    fn key(self) -> &'static str {
        match self {
            Caches::Cold => "cold",
            Caches::Warm => "warm",
        }
    }
}

/// What one measured request did, in the form the expectations file holds.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Counts {
    /// Database statements.
    pub queries: u32,
    /// Cache lookups, in process and in Redis.
    pub cache_gets: u32,
    /// Lookups that missed.
    pub cache_misses: u32,
    /// Values written to the Redis cache.
    pub cache_sets: u32,
    /// Plugin exports called.
    pub plugin_calls: u32,
    /// Host functions plugins called.
    pub host_calls: u32,
    /// Gather queries run.
    pub gathers: u32,
    /// Template renders entered.
    pub renders: u32,
    /// Each distinct statement, by fingerprint: how many times it ran and its
    /// normalised text (every literal and parameter a `?`), so a change to the
    /// file shows in review as the statement it is.
    pub statements: BTreeMap<String, Statement>,
}

/// One distinct statement of a request.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Statement {
    /// How many times the request ran it.
    pub count: u32,
    /// The normalised statement.
    pub sql: String,
}

impl Counts {
    fn of(s: &RequestProfileSnapshot) -> Self {
        let mut statements: BTreeMap<String, Statement> = BTreeMap::new();
        for (fingerprint, sql) in s.fingerprints.iter().zip(&s.statements) {
            statements
                .entry(fingerprint.clone())
                .or_insert_with(|| Statement {
                    count: 0,
                    sql: sql.clone(),
                })
                .count += 1;
        }
        Self {
            queries: s.queries,
            cache_gets: s.cache_gets,
            cache_misses: s.cache_misses,
            cache_sets: s.cache_sets,
            plugin_calls: s.plugin_calls,
            host_calls: s.host_calls,
            gathers: s.gathers,
            renders: s.renders,
            statements,
        }
    }

    /// What differs between `self` (expected) and `actual`, or `None`.
    pub fn mismatch(&self, actual: &Counts) -> Option<String> {
        if self == actual {
            return None;
        }
        let mut out = String::new();
        for (name, e, a) in [
            ("queries", self.queries, actual.queries),
            ("cache_gets", self.cache_gets, actual.cache_gets),
            ("cache_misses", self.cache_misses, actual.cache_misses),
            ("cache_sets", self.cache_sets, actual.cache_sets),
            ("plugin_calls", self.plugin_calls, actual.plugin_calls),
            ("host_calls", self.host_calls, actual.host_calls),
            ("gathers", self.gathers, actual.gathers),
            ("renders", self.renders, actual.renders),
        ] {
            if e != a {
                out.push_str(&format!("  {name}: expected {e}, got {a}\n"));
            }
        }
        let keys: std::collections::BTreeSet<&String> = self
            .statements
            .keys()
            .chain(actual.statements.keys())
            .collect();
        for key in keys {
            let (e, a) = (self.statements.get(key), actual.statements.get(key));
            let count = |s: Option<&Statement>| s.map_or(0, |s| s.count);
            if count(e) != count(a) {
                let sql = a.or(e).map_or("", |s| s.sql.as_str());
                out.push_str(&format!(
                    "  {key}: expected {}x, got {}x\n      {sql}\n",
                    count(e),
                    count(a)
                ));
            }
        }
        Some(out)
    }
}

/// One measured request.
pub struct Visit {
    /// The response status.
    pub status: u16,
    /// What it did.
    pub counts: Counts,
    /// The key it is recorded under: `page.visitor.caches`.
    pub key: String,
    /// The page it answered.
    pub body: String,
}

/// One write [`PerfSite::write`] sent.
pub struct Written {
    /// What it did.
    pub visit: Visit,
    /// How long the request took.
    pub elapsed: std::time::Duration,
    /// The cookies to send next.
    pub cookies: String,
}

/// A site of its own for performance tests.
pub struct PerfSite {
    /// The app, on the scratch database.
    pub app: TestApp,
    /// The scratch database. Never dropped, as the site is a `static`: the
    /// next run's `ScratchDb::drop_stale` removes it.
    _db: trovato_test_utils::ScratchDb,
    redis: redis::Client,
    /// The newest post's page, with three comments.
    pub item_path: String,
    user_cookies: String,
    admin_cookies: String,
    /// Held for a whole visit: tests in a binary run in parallel, and one
    /// test emptying the caches must not land inside another's request.
    one_at_a_time: tokio::sync::Mutex<()>,
    /// The session ids of the members tests made with [`Self::member`],
    /// which a cold start must not delete either.
    member_sessions: Mutex<Vec<String>>,
}

/// The Redis URL with the database number replaced by `db`.
pub(crate) fn perf_redis_url(db: u32) -> String {
    let base = trovato_test_utils::env::redis_url();
    let (base, query) = base
        .split_once('?')
        .map_or((base.as_str(), None), |(b, q)| (b, Some(q)));
    let after_scheme = base.find("://").map_or(0, |p| p + 3);
    let host_part = match base[after_scheme..].find('/') {
        Some(p) => &base[..after_scheme + p],
        None => base,
    };
    match query {
        Some(q) => format!("{host_part}/{db}?{q}"),
        None => format!("{host_part}/{db}"),
    }
}

/// What `trovato generate` writes for the performance site.
pub fn site_options() -> trovato_kernel::generate::GenerateOptions {
    trovato_kernel::generate::GenerateOptions {
        items: 40,
        // Three on each post, by three different members (`users` shares no
        // factor with `items`), so a per-comment cost shows on the item page.
        comments: 120,
        tags: 6,
        users: 7,
        media: 0,
        tiles: 0,
        menu_links: 0,
        seed: 1,
        batch: 1000,
        parallel: 1,
    }
}

/// The post the site's menu links to, the oldest: no page the tests measure is
/// its own, and its address is [`LINKED_ADDRESS`].
pub const LINKED_POST: &str = "SELECT md5('1:item:40')::uuid";

/// The address of [`LINKED_POST`].
pub const LINKED_ADDRESS: &str = "/perf-linked-post";

/// The titles of the site's menu links: a post by its address, a page of the
/// site under it, and a page elsewhere.
pub const MENU_TITLES: [&str; 3] = ["Perf linked post", "Perf search", "Perf elsewhere"];

/// Put three links in the `main` menu, which every page draws: without one a
/// cold page never resolves a link's address, and that statement was in no
/// recorded count.
///
/// Written here and not by `trovato generate`, whose `--menu-links` go to a
/// store no page reads yet.
async fn seed_menu(db: &sqlx::PgPool) {
    use trovato_kernel::models::{CreateMenuLink, CreateUrlAlias, MenuLink, UrlAlias};

    let post: uuid::Uuid = sqlx::query_scalar(LINKED_POST)
        .fetch_one(db)
        .await
        .expect("the oldest post's id");
    UrlAlias::create(
        db,
        CreateUrlAlias {
            source: format!("/item/{post}"),
            alias: LINKED_ADDRESS.to_string(),
            language: Some("en".to_string()),
            stage_id: None,
        },
    )
    .await
    .expect("give the oldest post an address");
    let [linked, search, elsewhere] = MENU_TITLES;
    let link = async |title: &str, path: &str, parent_id, weight| {
        let input = CreateMenuLink {
            menu_name: Some("main".to_string()),
            path: path.to_string(),
            title: title.to_string(),
            parent_id,
            weight: Some(weight),
            hidden: None,
            plugin: None,
            stage_id: None,
        };
        MenuLink::create(db, input)
            .await
            .expect("seed a menu link")
            .id
    };
    let top = link(linked, LINKED_ADDRESS, None, 0).await;
    link(search, "/search", Some(top), 0).await;
    link(elsewhere, "https://example.org/", None, 1).await;
}

/// A directory holding links to the [`SITE_PLUGINS`] directories only.
fn site_plugins_dir() -> std::path::PathBuf {
    // A place under `target/`, one per process and replaced each run:
    // `<target>/tmp`, which is what CARGO_TARGET_TMPDIR names. That variable is
    // set only when an integration test itself is compiled, not this library,
    // so the directory is found from the test binary, `<target>/<profile>/deps/`.
    let dir = std::env::current_exe()
        .expect("the test binary's path")
        .ancestors()
        .nth(3)
        .expect("a test binary under <target>/<profile>/deps")
        .join("tmp")
        // One per process: two copies of a target (the flake gate runs two at once) would
        // remove and relink each other's.
        .join(format!("perf-plugins-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create the perf plugin directory");
    for name in SITE_PLUGINS {
        let source = super::project_root().join("plugins").join(name);
        assert!(
            source.join(format!("{name}.wasm")).exists(),
            "the performance site needs {name}.wasm: build it as CI does"
        );
        #[cfg(unix)]
        std::os::unix::fs::symlink(&source, dir.join(name)).expect("link a site plugin");
    }
    dir
}

impl PerfSite {
    /// Build the site. Slow (a database, migrations, a generated site): one
    /// per test binary, through [`shared_site`].
    pub async fn start() -> Self {
        // The site lives in a `static`, which is never dropped: clear what
        // earlier runs left before making this one's.
        trovato_test_utils::ScratchDb::drop_stale("perf").await;
        let db = trovato_test_utils::ScratchDb::create("perf").await;
        trovato_kernel::db::run_migrations(db.pool())
            .await
            .expect("migrate the performance site");
        let redis_url = perf_redis_url(claim_redis_db().await);
        let redis = redis::Client::open(redis_url.as_str()).expect("perf Redis URL");
        {
            let mut conn = redis
                .get_multiplexed_async_connection()
                .await
                .expect("perf Redis");
            let _: () = redis::cmd("FLUSHDB")
                .query_async(&mut conn)
                .await
                .expect("flush the perf Redis database");
        }
        let plugins = site_plugins_dir();
        trovato_kernel::plugin::status::install_plugin(db.pool(), DISPLAY_EXAMPLE, "1.0.0")
            .await
            .expect("install the display example");
        sqlx::query("UPDATE plugin_status SET status = 1 WHERE name = $1")
            .bind(DISPLAY_EXAMPLE)
            .execute(db.pool())
            .await
            .expect("enable the display example");
        let url = db.url();
        // Read when the app starts its watcher.
        trovato_kernel::cache::generation::set_poll_interval_for_tests(POLL_EVERY);
        let app = TestApp::for_site(|c| {
            c.database_url = url;
            c.redis_url = redis_url;
            c.plugins_dirs = vec![plugins];
            c.disabled_plugins = Vec::new();
            c.runtime.profile_fingerprints = true;
            // Mail configured, so the signup and comment paths queue their
            // messages (BG18); no worker runs in a test, so nothing is sent.
            c.smtp_host = Some("127.0.0.1".to_string());
            c.smtp_port = 9;
            c.smtp_encryption = "none".to_string();
        })
        .await;
        for name in KERNEL_FEATURE_PLUGINS {
            app.ensure_plugin_enabled(name).await;
        }
        app.state.init_comments_service();

        trovato_kernel::generate::generate(&app.db, &site_options(), PASSWORD, |_| {})
            .await
            .expect("generate the performance site");
        // Open registration for the signup measurement (BG18) here, before
        // anything is measured: saved from the test, it would land inside
        // another test's measured request, as tests in a target run in
        // parallel.
        trovato_kernel::models::RegistrationMode::Open
            .save(&app.db)
            .await
            .expect("open registration");
        seed_menu(&app.db).await;
        // The generator wrote site settings the app had already read.
        app.state.clear_local_caches().await;
        indexes_ready(&app).await;

        let item_id: uuid::Uuid = sqlx::query_scalar("SELECT md5('1:item:1')::uuid")
            .fetch_one(&app.db)
            .await
            .expect("the newest post");
        let user_cookies = app.login("gen_user_1", PASSWORD).await;
        let admin_cookies = app.login("gen_admin", PASSWORD).await;
        // A signed-in session's first request registers it in the session
        // index (and writes an audit row): do that now, not in a measured
        // request.
        for cookies in [&user_cookies, &admin_cookies] {
            let response = app
                .request(
                    Request::get("/")
                        .header("cookie", cookies.as_str())
                        .body(Body::empty())
                        .expect("request"),
                )
                .await;
            let _ = to_bytes(response.into_body(), usize::MAX).await;
        }
        settle().await;

        Self {
            app,
            _db: db,
            redis,
            item_path: format!("/item/{item_id}"),
            user_cookies,
            admin_cookies,
            one_at_a_time: tokio::sync::Mutex::new(()),
            member_sessions: Mutex::new(Vec::new()),
        }
    }

    fn cookies(&self, visitor: Visitor) -> &str {
        match visitor {
            Visitor::Anonymous => "",
            Visitor::User => &self.user_cookies,
            Visitor::Admin => &self.admin_cookies,
        }
    }

    /// The session ids the two signed-in visitors hold, which a cold start
    /// must not delete.
    fn session_keys(&self) -> Vec<String> {
        let mut keys: Vec<String> = [&self.user_cookies, &self.admin_cookies]
            .iter()
            .flat_map(|c| c.split(';'))
            .filter_map(|kv| kv.trim().split_once('='))
            .map(|(_, v)| v.to_string())
            .collect();
        keys.extend(
            self.member_sessions
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .iter()
                .cloned(),
        );
        keys
    }

    /// A member of its own, signed in with `password` and its session
    /// registered: `(id, name, cookies)`.
    ///
    /// Made while no visit is measured, and settled before one is: making an
    /// account and signing it in bump the user cache generation, which must
    /// not land inside another test's measured request. Its session is kept
    /// by every cold start from now on, as the shared visitors' are.
    pub async fn member(&self, prefix: &str, password: &str) -> (uuid::Uuid, String, String) {
        let _turn = self.turn().await;
        let name = format!("{prefix}_{}", uuid::Uuid::now_v7().simple());
        self.app
            .create_test_user(&name, password, &format!("{name}@perf.example.test"))
            .await;
        let id = super::user_id_of(&self.app, &name).await;
        let cookies = self.app.login(&name, password).await;
        let response = self
            .app
            .request(
                Request::get("/")
                    .header("cookie", cookies.as_str())
                    .body(Body::empty())
                    .expect("request"),
            )
            .await;
        let _ = to_bytes(response.into_body(), usize::MAX).await;
        self.member_sessions
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .extend(
                cookies
                    .split(';')
                    .filter_map(|kv| kv.trim().split_once('='))
                    .map(|(_, v)| v.to_string()),
            );
        settle().await;
        (id, name, cookies)
    }

    /// Empty every cache: the in-process ones, and every Redis key but the
    /// sessions, the session index (without its entry a registered session
    /// counts as revoked and is ended) and the cache generation counters
    /// (deleting those would make the generation watcher clear caches at a
    /// moment of its choosing).
    async fn make_cold(&self) {
        self.app.state.clear_local_caches().await;
        let keep = self.session_keys();
        let mut conn = self
            .redis
            .get_multiplexed_async_connection()
            .await
            .expect("perf Redis");
        let keys: Vec<String> = redis::cmd("KEYS")
            .arg("*")
            .query_async(&mut conn)
            .await
            .expect("list perf Redis keys");
        for key in keys {
            if key == "cache:gen" || key.starts_with("user_sessions:") || keep.contains(&key) {
                continue;
            }
            let _: () = redis::cmd("DEL")
                .arg(&key)
                .query_async(&mut conn)
                .await
                .expect("delete a perf Redis key");
        }
    }

    async fn request(
        &self,
        visitor: Visitor,
        path: &str,
        extra_query: bool,
    ) -> (u16, RequestProfileSnapshot, String) {
        let mut request = Request::get(path);
        let cookies = self.cookies(visitor);
        if !cookies.is_empty() {
            request = request.header("cookie", cookies);
        }
        if extra_query {
            request = request.header("x-perf-extra-query", "1");
        }
        let response = self
            .app
            .request(request.body(Body::empty()).expect("request"))
            .await;
        let status = response.status().as_u16();
        let snapshot = response
            .extensions()
            .get::<RequestProfileSnapshot>()
            .cloned()
            .expect("the timing layer leaves a profile in every response");
        let body = to_bytes(response.into_body(), usize::MAX)
            .await
            .map(|b| String::from_utf8_lossy(&b).into_owned())
            .unwrap_or_default();
        (status, snapshot, body)
    }

    /// POST `json` to `path` as `visitor` and say what the write did, under
    /// the key `page.visitor.post` (BG18: the signup and comment paths, where
    /// queueing mail must add one insert and nothing else).
    ///
    /// The front page is loaded first, for the CSRF token a signed-in API
    /// write needs; that request is not measured.
    pub async fn submit(
        &self,
        page: &str,
        visitor: Visitor,
        path: &str,
        json: serde_json::Value,
    ) -> Visit {
        let _turn = self.turn().await;
        // From a known cache state, as a cold visit is: tests run in parallel,
        // so whatever ran just before must not decide what this request finds
        // cached. The token page then warms the same caches every time.
        self.make_cold().await;
        let (_, _, html) = self.request(visitor, "/", false).await;
        let marker = "name=\"csrf-token\" content=\"";
        let token = html
            .find(marker)
            .and_then(|start| html[start + marker.len()..].split('"').next())
            .unwrap_or_default()
            .to_string();
        settle().await;

        let mut request = Request::post(path)
            .header("content-type", "application/json")
            .header("x-csrf-token", token);
        let cookies = self.cookies(visitor);
        if !cookies.is_empty() {
            request = request.header("cookie", cookies);
        }
        let response = self
            .app
            .request(request.body(Body::from(json.to_string())).expect("request"))
            .await;
        let status = response.status().as_u16();
        let snapshot = response
            .extensions()
            .get::<RequestProfileSnapshot>()
            .cloned()
            .expect("the timing layer leaves a profile in every response");
        let body = to_bytes(response.into_body(), usize::MAX)
            .await
            .map(|b| String::from_utf8_lossy(&b).into_owned())
            .unwrap_or_default();
        // The write bumps cache generations (a registration bumps the user
        // cache), and the watcher acts on a bump on its next poll: let it
        // land now, inside this turn, and not inside the next test's warm
        // visit, between its warm-up and its measured request.
        settle().await;
        Visit {
            status,
            counts: Counts::of(&snapshot),
            key: format!("{page}.{}.post", visitor.key()),
            body,
        }
    }
    /// The session cookies `visitor` signs in with.
    pub fn cookies_of(&self, visitor: Visitor) -> &str {
        self.cookies(visitor)
    }

    /// Load `page` with `cookies`, then send the write `post` makes of that
    /// page's HTML, and say what the write did under `key`, how long it took
    /// (the request alone, from sending it to reading its whole body), and
    /// the cookies to send next (the ones it reissued, or `cookies`).
    ///
    /// With no `cookies` (an anonymous visitor), the write carries whatever
    /// cookies the page set, as a browser would: a form the page rendered
    /// keeps its state in the session the page started.
    ///
    /// With `cold`, the caches are emptied before the page loads, as
    /// [`Self::submit`] does: the page then warms the same caches on every
    /// run, so the write's counts are the same on every run too. Without it
    /// nothing is emptied, for timing a write the way a busy site serves it.
    pub async fn write(
        &self,
        key: &str,
        cookies: &str,
        page: &str,
        cold: bool,
        post: impl FnOnce(&str) -> Request<Body>,
    ) -> Written {
        let _turn = self.turn().await;
        if cold {
            // Whatever ran before (a sign in, another test's write) has
            // landed: the turn is given settled.
            self.make_cold().await;
        }
        let mut get = Request::get(page);
        if !cookies.is_empty() {
            get = get.header("cookie", cookies);
        }
        let response = self
            .app
            .request(get.body(Body::empty()).expect("request"))
            .await;
        assert_eq!(
            response.status().as_u16(),
            200,
            "{key}: {page} did not load"
        );
        let cookies = if cookies.is_empty() {
            super::extract_cookies(&response)
        } else {
            cookies.to_string()
        };
        let html = to_bytes(response.into_body(), usize::MAX)
            .await
            .map(|b| String::from_utf8_lossy(&b).into_owned())
            .unwrap_or_default();
        let mut request = post(&html);
        if !cookies.is_empty() {
            request
                .headers_mut()
                .insert("cookie", cookies.parse().expect("cookie header"));
        }
        if cold {
            settle().await;
        }

        let started = std::time::Instant::now();
        let response = self.app.request(request).await;
        let status = response.status().as_u16();
        let reissued = super::extract_cookies(&response);
        let snapshot = response
            .extensions()
            .get::<RequestProfileSnapshot>()
            .cloned()
            .expect("the timing layer leaves a profile in every response");
        let body = to_bytes(response.into_body(), usize::MAX)
            .await
            .map(|b| String::from_utf8_lossy(&b).into_owned())
            .unwrap_or_default();
        let elapsed = started.elapsed();
        // As in `submit`: the write's own cache generation bumps land inside
        // this turn, not inside the next test's measured request.
        settle().await;

        Written {
            visit: Visit {
                status,
                counts: Counts::of(&snapshot),
                key: key.to_string(),
                body,
            },
            elapsed,
            cookies: if reissued.is_empty() {
                cookies
            } else {
                reissued
            },
        }
    }

    /// Load `path` as `visitor` with `caches`, and say what the request did.
    pub async fn visit(&self, page: &str, visitor: Visitor, caches: Caches, path: &str) -> Visit {
        self.visit_with(page, visitor, caches, path, false).await
    }

    /// [`Self::visit`], optionally asking the test router for one more
    /// statement.
    pub async fn visit_with(
        &self,
        page: &str,
        visitor: Visitor,
        caches: Caches,
        path: &str,
        extra_query: bool,
    ) -> Visit {
        let _turn = self.turn().await;
        self.visit_in_turn(page, visitor, caches, path, extra_query)
            .await
    }

    /// This test's turn on the site: no other test of the process visits,
    /// submits or writes until the guard drops. Every write's cache
    /// generation bumps, whoever made them and whether or not they held the
    /// turn, have been acted on before it is given: a holder before may have
    /// let go with its bumps on the way (a test holding the site
    /// [`Self::alone`] lets go by dropping the guard, which cannot wait).
    async fn turn(&self) -> tokio::sync::MutexGuard<'_, ()> {
        let turn = self.one_at_a_time.lock().await;
        settle().await;
        turn
    }

    /// The site to one test alone until the guard drops: no other test
    /// visits, submits or writes meanwhile. For a test that adds content of a
    /// shape the other pages do not expect (a type with a reference field
    /// makes every item page look for referrers) and removes it before it
    /// lets go. It visits through [`Alone::visit`].
    pub async fn alone(&self) -> Alone<'_> {
        Alone {
            site: self,
            _turn: self.turn().await,
        }
    }

    /// [`Self::visit_with`] for a caller already holding the turn.
    async fn visit_in_turn(
        &self,
        page: &str,
        visitor: Visitor,
        caches: Caches,
        path: &str,
        extra_query: bool,
    ) -> Visit {
        match caches {
            Caches::Cold => self.make_cold().await,
            Caches::Warm => {
                // Warmed from empty, so every cache the page reads was loaded
                // by the request just before: a cache kept for a time (the
                // view counter's setting, 60 s) and loaded by an earlier test
                // would otherwise expire between the two on a slow or busy
                // machine and count its statement again.
                self.make_cold().await;
                self.request(visitor, path, false).await;
            }
        }
        // Writes made by the request before (a login, a view count) bump
        // cache generations, and the watcher acts on a bump on its next
        // poll: let it, so it never lands inside the measured request.
        settle().await;
        let (status, snapshot, body) = self.request(visitor, path, extra_query).await;
        let key = format!("{page}.{}.{}", visitor.key(), caches.key());
        // The member's visits are signed in and the anonymous ones are not,
        // or the counts are of the wrong visitor. (The administrator's pages
        // answer 200 only when signed in.)
        let signed_in = body.contains("site-nav__logout");
        match visitor {
            Visitor::User => assert!(signed_in, "{key}: the member was not signed in"),
            Visitor::Anonymous => assert!(!signed_in, "{key}: the visitor was signed in"),
            Visitor::Admin => {}
        }
        Visit {
            status,
            counts: Counts::of(&snapshot),
            key,
            body,
        }
    }
}

/// The performance site held by one test alone ([`PerfSite::alone`]).
pub struct Alone<'a> {
    site: &'a PerfSite,
    _turn: tokio::sync::MutexGuard<'a, ()>,
}

impl Alone<'_> {
    /// [`PerfSite::visit`], while this test holds the site alone.
    pub async fn visit(&self, page: &str, visitor: Visitor, caches: Caches, path: &str) -> Visit {
        self.site
            .visit_in_turn(page, visitor, caches, path, false)
            .await
    }
}

/// Run `cleanup` when the current test ends, holding the shared site
/// [`PerfSite::alone`], and settle its writes before letting go: a cleanup
/// runs after the test's body, outside its turn, and a write there would
/// otherwise bump a cache generation inside another test's measured visit.
/// Every cleanup of a performance test goes through here: what a page reads
/// through a cache (a site setting, a gather) is not always plain to see.
pub fn defer_cleanup_alone<F, Fut>(cleanup: F)
where
    F: FnOnce() -> Fut + Send + 'static,
    Fut: std::future::Future<Output = ()> + Send + 'static,
{
    super::defer_cleanup(move || async move {
        let site = shared_site();
        let alone = site.alone().await;
        cleanup().await;
        settle().await;
        drop(alone);
    });
}

/// The site every performance test in a binary shares.
static SITE: OnceLock<PerfSite> = OnceLock::new();

/// The shared [`PerfSite`], built on the shared runtime on first use.
pub fn shared_site() -> &'static PerfSite {
    // Statements are counted by the query listener, as in production
    // (`init_tracing`). The binary's one global subscriber, installed once
    // even when building the site fails, so a second test reports that
    // failure rather than a second subscriber.
    static SUBSCRIBER: std::sync::Once = std::sync::Once::new();
    SUBSCRIBER.call_once(|| {
        use tracing_subscriber::layer::SubscriberExt;
        tracing::subscriber::set_global_default(
            tracing_subscriber::registry()
                .with(trovato_kernel::telemetry::query_listener::query_listener()),
        )
        .expect("the performance tests install the only subscriber");
    });
    SITE.get_or_init(|| {
        let handle = super::SHARED_RT.handle().clone();
        std::thread::spawn(move || handle.block_on(PerfSite::start()))
            .join()
            .expect("performance site init thread panicked")
    })
}

/// Whether this run regenerates expected counts.
pub fn recording() -> bool {
    std::env::var("TROVATO_BLESS_COUNTS").as_deref() == Ok("1")
}

/// Read the expected counts for one page, visitor and cache state.
pub fn expected(key: &str) -> Option<Counts> {
    read_case(&expectations_path(), key)
}

/// Read one case, rejecting misplaced tables and malformed files.
pub fn read_case(dir: &std::path::Path, key: &str) -> Option<Counts> {
    let path = dir.join(format!("{key}.toml"));
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return None,
        Err(e) => panic!("cannot read {}: {e}", path.display()),
    };
    let mut cases: BTreeMap<String, Counts> =
        toml::from_str(&text).unwrap_or_else(|e| panic!("{} does not parse: {e}", path.display()));
    assert_eq!(cases.len(), 1, "expected one case in {}", path.display());
    Some(
        cases
            .remove(key)
            .unwrap_or_else(|| panic!("missing {key} in {}", path.display())),
    )
}

/// Write one measured case without touching any other page.
pub fn write_case(dir: &std::path::Path, key: &str, counts: &Counts) {
    assert!(!key.contains(['/', '\\']));
    let body = toml::to_string_pretty(&BTreeMap::from([(key, counts)])).expect("serialize counts");
    std::fs::create_dir_all(dir).expect("create counts directory");
    std::fs::write(dir.join(format!("{key}.toml")), body).expect("write counts");
}

/// Check `visit` against the file: panics with the difference, or records it.
pub fn check(visit: &Visit) {
    check_answered(visit, 200);
}

/// [`check`], for a request whose success answers `status` (a redirect after
/// a form, `201` after a create).
pub fn check_answered(visit: &Visit, status: u16) {
    check_answered_in(visit, status, &expectations_path());
}

/// Check or regenerate a response in the supplied fixture directory.
pub fn check_answered_in(visit: &Visit, status: u16, dir: &std::path::Path) {
    assert_eq!(
        visit.status, status,
        "{} answered {}: {}",
        visit.key, visit.status, visit.body
    );
    // A page with empty caches reads the database: none counted means the
    // counting is broken, not that the page is free.
    assert!(
        !visit.key.ends_with(".cold") || visit.counts.queries > 0,
        "{} counted no statement with cold caches: is the query listener installed?",
        visit.key
    );
    if recording() {
        write_case(dir, &visit.key, &visit.counts);
        return;
    }
    let Some(expected) = read_case(dir, &visit.key) else {
        panic!(
            "no expected counts for {} in {}; record them with TROVATO_BLESS_COUNTS=1.\nActual: {:#?}",
            visit.key,
            dir.display(),
            visit.counts
        );
    };
    if let Some(diff) = expected.mismatch(&visit.counts) {
        panic!(
            "{} does different work than tests/fixtures/performance_counts/ expects:\n{diff}\
             If the change is intended, update the file in the same commit \
             (TROVATO_BLESS_COUNTS=1 rewrites it).",
            visit.key
        );
    }
}
