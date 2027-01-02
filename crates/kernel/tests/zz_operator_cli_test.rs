#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! `trovato user create`, `trovato cache clear` (B165) and `trovato install`
//! (B272), through the real binary.
//!
//! An operator's account import and a direct database write both used to need
//! more than the command line gave: the first a SQL `INSERT INTO users`, the
//! second a server restart. A fresh deployment used to need a third thing the
//! command line could not do at all: the first administrator, which only the
//! web installer could create, so a container stack with nobody to open a
//! browser at it never finished installing and cron never ran. Each test here
//! runs `trovato` as a child process against a scratch database of its own,
//! and the cache and install tests run a real `trovato serve` beside it,
//! because what is under test is one process telling another, or the
//! installed state a running server actually reads.
//!
//! Named to sort after every other kernel test target, so adding it does not
//! move any existing kernel target to a different CI shard
//! (`scripts/ci-test-shard.sh` partitions by sorted index).
//!
//! Requires Postgres and Redis; runs in CI.

mod common;

use std::net::TcpListener as StdListener;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

use sqlx::PgPool;
use tokio::io::AsyncWriteExt;
use tokio::process::{Child, Command};
use trovato_kernel::models::{CreateUser, SiteConfig, User};
use trovato_test_utils::ScratchDb;
use uuid::Uuid;

/// A Redis logical database of this test's own.
///
/// What the tests that clear or bump caches (`cache clear`, `import`,
/// `install`, `item delete`) need kept apart is Redis state: the cache
/// generation counters in the hash `cache:gen`, which every running server
/// polls and answers by dropping the kind that moved, and the search settings
/// copy. A bump in one test would make another test's running server drop the
/// item that test needs it to keep. The kernel never uses Redis pub/sub, so a
/// logical database isolates all of it. These tests used to take one mutex
/// for their whole body instead, which made each one's reported time include
/// the wait for every test before it.
///
/// [`IsolatedRedis::claim`] takes one of databases 6 to 9 by a `SET NX` claim
/// key in database 0, so two tests never share one, in one process (libtest)
/// or in many (nextest). It empties the database when it takes and when it
/// gives it back. While held it is also this thread's Redis: [`command`] and
/// [`redis_url`] read it, and every test here runs on the one thread of its
/// own `#[tokio::test]` runtime.
///
/// Set `B575D_SHARED_REDIS=1` to make every claim the shared database 0
/// instead, which is the behaviour before the isolation: it is how
/// `a_bump_in_one_test_never_reaches_another_tests_server` is shown to fail.
struct IsolatedRedis {
    /// Database 0's URL, where the claim keys live. Empty when shared.
    base: String,
    index: u32,
    token: String,
    url: String,
}

thread_local! {
    /// The Redis URL the current test's children and clients use.
    static REDIS_URL: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
}

/// The Redis URL the current test uses: its claimed database, or the shared one.
fn redis_url() -> String {
    REDIS_URL
        .with(|url| url.borrow().clone())
        .unwrap_or_else(trovato_test_utils::env::redis_url)
}

/// `url` without its database path or query: `redis://host:port`.
fn redis_server_url(url: &str) -> String {
    let without_query = url.split_once('?').map_or(url, |(base, _)| base);
    let after_scheme = without_query.find("://").map_or(0, |at| at + 3);
    match without_query[after_scheme..].find('/') {
        Some(slash) => without_query[..after_scheme + slash].to_string(),
        None => without_query.to_string(),
    }
}

/// The databases this target claims. `test-all.sh` gives lane k database k and
/// allows at most 5 lanes, the scale and generation tests keep 11 to 15, and
/// 10 is the quiet database (`common::own_site::QUIET_REDIS_DB`) that servers
/// which must hear no cache generation bump read, so 6 to 9 belong to this
/// target alone. CI runs four test threads, one claim each at most.
const FIRST_DB: u32 = 6;
const LAST_DB: u32 = 9;

impl IsolatedRedis {
    fn claim_key(index: u32) -> String {
        format!("trovato:test:zz_operator_cli:redis_db:{index}")
    }

    /// Take a free database, waiting for one if all five are held.
    fn claim() -> Self {
        let shared = trovato_test_utils::env::redis_url();
        if std::env::var_os("B575D_SHARED_REDIS").is_some() {
            REDIS_URL.with(|url| *url.borrow_mut() = Some(shared.clone()));
            return Self {
                base: String::new(),
                index: 0,
                token: String::new(),
                url: shared,
            };
        }
        let server = redis_server_url(&shared);
        let base = format!("{server}/0");
        let client = redis::Client::open(base.as_str()).expect("open Redis");
        let mut conn = client.get_connection().expect("connect to Redis");
        let token = Uuid::now_v7().to_string();
        let deadline = Instant::now() + Duration::from_secs(120);
        loop {
            for index in FIRST_DB..=LAST_DB {
                // 15 minutes: a claim a crashed run left expires on its own, and a
                // holder past that finds it gone and empties nothing.
                let got: Option<String> = redis::cmd("SET")
                    .arg(Self::claim_key(index))
                    .arg(&token)
                    .arg("NX")
                    .arg("EX")
                    .arg(900)
                    .query(&mut conn)
                    .expect("claim a Redis database");
                if got.is_some() {
                    let url = format!("{server}/{index}");
                    let me = Self {
                        base,
                        index,
                        token,
                        url,
                    };
                    me.flush();
                    me.activate();
                    return me;
                }
            }
            assert!(
                Instant::now() < deadline,
                "no free Redis logical database in two minutes"
            );
            std::thread::sleep(Duration::from_millis(200));
        }
    }

    /// Make this the Redis the current test's children and clients use again.
    fn activate(&self) {
        REDIS_URL.with(|url| *url.borrow_mut() = Some(self.url.clone()));
    }

    /// Empty this database; a Redis that refuses is an error, never a
    /// dirty database handed on as clean.
    fn flush(&self) {
        let client = redis::Client::open(self.url.as_str()).expect("open Redis");
        let mut conn = client.get_connection().expect("connect to Redis");
        redis::cmd("FLUSHDB")
            .query::<()>(&mut conn)
            .expect("FLUSHDB the claimed Redis database");
        let size: u64 = redis::cmd("DBSIZE")
            .query(&mut conn)
            .expect("DBSIZE the claimed Redis database");
        assert_eq!(
            size, 0,
            "a claimed Redis database is not empty after FLUSHDB"
        );
    }

    /// Whether this test still owns its claim (it expires after 15 minutes).
    fn owns_claim(&self) -> bool {
        let Ok(client) = redis::Client::open(self.base.as_str()) else {
            return false;
        };
        let Ok(mut conn) = client.get_connection() else {
            return false;
        };
        let held: redis::RedisResult<Option<String>> = redis::cmd("GET")
            .arg(Self::claim_key(self.index))
            .query(&mut conn);
        matches!(held, Ok(Some(ref t)) if *t == self.token)
    }
}

impl Drop for IsolatedRedis {
    fn drop(&mut self) {
        REDIS_URL.with(|url| {
            let mut url = url.borrow_mut();
            if url.as_deref() == Some(self.url.as_str()) {
                *url = None;
            }
        });
        // Only the owner empties the database: a claim that expired under a
        // paused test belongs to someone else now.
        if self.index == 0 || !self.owns_claim() {
            return;
        }
        if let Ok(client) = redis::Client::open(self.url.as_str())
            && let Ok(mut conn) = client.get_connection()
        {
            let _: redis::RedisResult<()> = redis::cmd("FLUSHDB").query(&mut conn);
        }
        // Delete the claim only while it is still ours, in one step.
        if let Ok(client) = redis::Client::open(self.base.as_str())
            && let Ok(mut conn) = client.get_connection()
        {
            let _: redis::RedisResult<i64> = redis::Script::new(
                "if redis.call('GET', KEYS[1]) == ARGV[1] then \
                 return redis.call('DEL', KEYS[1]) else return 0 end",
            )
            .key(Self::claim_key(self.index))
            .arg(&self.token)
            .invoke(&mut conn);
        }
    }
}

/// A password long enough for the admin form's rule (12 to 128 characters).
const PASSWORD: &str = "operator-cli-password-1";

fn bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_trovato"))
}

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// A directory under the system temp directory, removed on drop.
struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("trovato-{label}-{}", Uuid::now_v7().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A `trovato` command with a clean environment, so the developer's `.env`
/// and the suite's shared `DATABASE_URL` cannot leak in. No plugins: these
/// tests are about the kernel.
fn command(database_url: &str, work: &TempDir) -> Command {
    let mut cmd = Command::new(bin());
    cmd.env_clear()
        .current_dir(&work.0)
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("DATABASE_URL", database_url)
        .env("REDIS_URL", redis_url())
        .env("DATABASE_MAX_CONNECTIONS", "5")
        .env("RUST_LOG", "warn")
        .env("TEMPLATES_DIR", repo_root().join("templates"))
        .env("STATIC_DIR", repo_root().join("static"))
        .env("UPLOADS_DIR", work.0.join("uploads"))
        .env("THEMES_DIR", work.0.join("themes"))
        .env("PLUGINS_DIR", work.0.join("plugins"))
        .env("COOKIE_SECURE", "never")
        .kill_on_drop(true);
    cmd
}

/// What a finished command said.
struct Ran {
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

impl Ran {
    fn all(&self) -> String {
        format!(
            "exit {:?}\n--- stdout\n{}--- stderr\n{}",
            self.code, self.stdout, self.stderr
        )
    }
}

/// Run `trovato <args>` to completion, writing `stdin` to it.
async fn run(database_url: &str, args: &[&str], stdin: &str) -> Ran {
    let work = TempDir::new("cli");
    let mut child = command(database_url, &work)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn trovato");
    let mut input = child.stdin.take().unwrap();
    input.write_all(stdin.as_bytes()).await.unwrap();
    drop(input);
    let out = child.wait_with_output().await.unwrap();
    Ran {
        code: out.status.code(),
        stdout: String::from_utf8_lossy(&out.stdout).to_string(),
        stderr: String::from_utf8_lossy(&out.stderr).to_string(),
    }
}

/// [`run`], with extra environment variables set on the child (for
/// TROVATO_INSTALL_* in the install tests).
async fn run_with_env(database_url: &str, args: &[&str], stdin: &str, env: &[(&str, &str)]) -> Ran {
    let work = TempDir::new("cli-env");
    let mut cmd = command(database_url, &work);
    cmd.args(args);
    for (key, value) in env {
        cmd.env(key, value);
    }
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn trovato");
    let mut input = child.stdin.take().unwrap();
    input.write_all(stdin.as_bytes()).await.unwrap();
    drop(input);
    let out = child.wait_with_output().await.unwrap();
    Ran {
        code: out.status.code(),
        stdout: String::from_utf8_lossy(&out.stdout).to_string(),
        stderr: String::from_utf8_lossy(&out.stderr).to_string(),
    }
}

/// A scratch database with every kernel migration applied, copied from the
/// one template this test process migrates
/// ([`common::migrated_db::migrated_scratch_db`]).
///
/// It also installs the process TLS provider: these tests run on their own
/// `#[tokio::test]` runtimes, not `common::run_test` (which installs it), and
/// the kernel services a test builds here (`CronService`, `AppState`) make
/// HTTP clients that panic with "No provider set" without one. Every test
/// starts here, so none depends on another having installed it first.
async fn migrated(label: &str) -> ScratchDb {
    trovato_kernel::tls::install_crypto_provider();
    let db = common::migrated_db::migrated_scratch_db(label).await;
    // These tests sign in as the installer's administrator with a password
    // alone, at an address where passkeys work, to test the commands; the
    // second factor its role requires by default would hold it
    // (`common::admin_role_without_second_factor` says why).
    common::admin_role_without_second_factor(db.pool()).await;
    db
}

#[derive(sqlx::FromRow)]
struct Account {
    id: Uuid,
    mail: Option<String>,
    pass: String,
    status: i16,
    is_admin: bool,
}

async fn account(pool: &PgPool, name: &str) -> Option<Account> {
    sqlx::query_as(
        "SELECT id, mail, pass, status, EXISTS (SELECT 1 FROM user_roles ur \
         JOIN roles r ON r.id = ur.role_id WHERE ur.user_id = users.id AND r.is_admin) AS is_admin \
         FROM users WHERE name = $1",
    )
    .bind(name)
    .fetch_optional(pool)
    .await
    .unwrap()
}

/// Make `user` an administrator the only way there is: hold the role with the
/// every permission property.
async fn give_administrator(pool: &PgPool, user: Uuid) {
    sqlx::query(
        "INSERT INTO user_roles (user_id, role_id) \
         SELECT $1, id FROM roles WHERE is_admin AND tenant_id IS NULL ORDER BY name LIMIT 1 \
         ON CONFLICT DO NOTHING",
    )
    .bind(user)
    .execute(pool)
    .await
    .unwrap();
}

async fn holds_role_named(pool: &PgPool, user: Uuid, role: &str) -> bool {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM user_roles ur JOIN roles r ON r.id = ur.role_id \
         WHERE ur.user_id = $1 AND r.name = $2 AND r.is_admin)",
    )
    .bind(user)
    .bind(role)
    .fetch_one(pool)
    .await
    .unwrap()
}

async fn user_count(pool: &PgPool) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM users")
        .fetch_one(pool)
        .await
        .unwrap()
}

/// A password verifies against `user`'s stored hash, the check login makes.
async fn password_verifies(pool: &PgPool, name: &str, password: &str) -> bool {
    trovato_kernel::models::User::find_by_name(pool, name)
        .await
        .unwrap()
        .expect("the account exists")
        .verify_password(password)
}

// =============================================================================
// trovato user create
// =============================================================================

/// How many `account.created` rows name `user_id`: exactly one per account.
async fn account_created_count(pool: &sqlx::PgPool, user_id: uuid::Uuid) -> i64 {
    sqlx::query_scalar(
        "SELECT COUNT(*) FROM security_audit_log WHERE kind = 'account.created' AND user_id = $1",
    )
    .bind(user_id)
    .fetch_one(pool)
    .await
    .unwrap()
}

#[tokio::test]
async fn user_create_makes_an_account_that_can_log_in() {
    let db = migrated("cli_user_create").await;
    sqlx::query("INSERT INTO roles (id, name) VALUES ($1, 'cli_editor')")
        .bind(Uuid::now_v7())
        .execute(db.pool())
        .await
        .unwrap();

    let ran = run(
        &db.url(),
        &[
            "user",
            "create",
            "cli_alice",
            "--mail",
            "alice@example.com",
            "--role",
            "cli_editor",
        ],
        &format!("{PASSWORD}\n"),
    )
    .await;
    assert_eq!(ran.code, Some(0), "{}", ran.all());
    assert!(
        !ran.all().contains(PASSWORD),
        "the password must never be printed:\n{}",
        ran.all()
    );

    let alice = account(db.pool(), "cli_alice")
        .await
        .expect("the account exists");
    assert_eq!(alice.mail.as_deref(), Some("alice@example.com"));
    assert_eq!(alice.status, 1, "active unless --blocked");
    assert!(!alice.is_admin, "the command never makes a superuser");
    assert!(
        password_verifies(db.pool(), "cli_alice", PASSWORD).await,
        "the password read from stdin is the one that logs in"
    );

    let roles: Vec<String> = sqlx::query_scalar(
        "SELECT r.name FROM roles r JOIN user_roles ur ON ur.role_id = r.id WHERE ur.user_id = $1",
    )
    .bind(alice.id)
    .fetch_all(db.pool())
    .await
    .unwrap();
    assert_eq!(roles, vec!["cli_editor".to_string()]);

    // The security audit trail records the role grant, as the admin form's
    // role checkboxes do (`RoleService::assign_to_user`).
    let events: Vec<String> =
        sqlx::query_scalar("SELECT kind FROM security_audit_log WHERE user_id = $1 ORDER BY id")
            .bind(alice.id)
            .fetch_all(db.pool())
            .await
            .unwrap();
    assert!(
        events.iter().any(|k| k == "user.roles_changed"),
        "role grant audited: {events:?}"
    );

    // And the account's own creation, as the admin "Add user" form's does:
    // `details.path` says this came from the command line, not a site that
    // was ever running to have an authenticated operator in the usual sense.
    let details: serde_json::Value = sqlx::query_scalar(
        "SELECT details FROM security_audit_log WHERE kind = 'account.created' AND user_id = $1",
    )
    .bind(alice.id)
    .fetch_one(db.pool())
    .await
    .expect("account.created is audited");
    assert_eq!(
        account_created_count(db.pool(), alice.id).await,
        1,
        "exactly one account.created"
    );
    assert_eq!(details["path"], "cli");
    assert_eq!(details["active"], true);
    assert_eq!(details["by"], "operator");
}

#[tokio::test]
async fn user_create_blocked_and_without_a_password() {
    let db = migrated("cli_user_nopass").await;

    // No stdin at all: --no-password must not wait for one.
    let ran = run(
        &db.url(),
        &[
            "user",
            "create",
            "cli_bob",
            "--mail",
            "bob@example.com",
            "--no-password",
            "--blocked",
        ],
        "",
    )
    .await;
    assert_eq!(ran.code, Some(0), "{}", ran.all());

    let bob = account(db.pool(), "cli_bob").await.expect("account exists");
    assert_eq!(bob.status, 0, "--blocked creates a blocked account");
    assert!(
        bob.pass.is_empty(),
        "--no-password stores no password, so nothing logs in until a reset"
    );
    assert!(!password_verifies(db.pool(), "cli_bob", "").await);

    let details: serde_json::Value = sqlx::query_scalar(
        "SELECT details FROM security_audit_log WHERE kind = 'account.created' AND user_id = $1",
    )
    .bind(bob.id)
    .fetch_one(db.pool())
    .await
    .expect("account.created is audited");
    assert_eq!(
        account_created_count(db.pool(), bob.id).await,
        1,
        "exactly one account.created"
    );
    assert_eq!(details["path"], "cli");
    assert_eq!(
        details["active"], false,
        "--blocked starts the account inactive"
    );
    assert_eq!(details["by"], "operator");

    // The reset the command points at is what lets it log in.
    let reset = run(
        &db.url(),
        &["user", "reset-password", "cli_bob"],
        &format!("{PASSWORD}\n"),
    )
    .await;
    assert_eq!(reset.code, Some(0), "{}", reset.all());
    assert!(password_verifies(db.pool(), "cli_bob", PASSWORD).await);
}

#[tokio::test]
async fn user_create_refuses_what_the_admin_form_refuses() {
    let db = migrated("cli_user_refuse").await;
    let first = run(
        &db.url(),
        &["user", "create", "cli_carol", "--mail", "carol@example.com"],
        &format!("{PASSWORD}\n"),
    )
    .await;
    assert_eq!(first.code, Some(0), "{}", first.all());
    let before = user_count(db.pool()).await;
    let events_before: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM security_audit_log WHERE kind = 'account.created'",
    )
    .fetch_one(db.pool())
    .await
    .unwrap();
    assert_eq!(
        events_before, 1,
        "this database's one account, created once, has one account.created"
    );

    // (args, stdin, what the message must say)
    let cases: Vec<(Vec<&str>, String, &str)> = vec![
        (
            vec!["user", "create", "CLI_Carol", "--mail", "other@example.com"],
            format!("{PASSWORD}\n"),
            "Username 'CLI_Carol' is already taken.",
        ),
        (
            vec!["user", "create", "cli_dave", "--mail", "Carol@Example.com"],
            format!("{PASSWORD}\n"),
            "Email 'Carol@Example.com' is already in use.",
        ),
        (
            vec!["user", "create", "cli_dave", "--mail", "dave@example.com"],
            "short\n".to_string(),
            "Password must be at least 12 characters.",
        ),
        (
            vec!["user", "create", "cli_dave", "--mail", "dave@example.com"],
            "\n".to_string(),
            "Password is required.",
        ),
        (
            vec![
                "user",
                "create",
                "cli_dave",
                "--mail",
                "dave@example.com",
                "--role",
                "no_such_role",
            ],
            format!("{PASSWORD}\n"),
            "Role 'no_such_role' not found.",
        ),
    ];
    for (args, stdin, says) in cases {
        let ran = run(&db.url(), &args, &stdin).await;
        assert_eq!(ran.code, Some(1), "{args:?} must exit 1:\n{}", ran.all());
        assert!(
            ran.stderr.contains(says),
            "{args:?} must say {says:?}:\n{}",
            ran.all()
        );
        assert!(!ran.all().contains(PASSWORD), "{}", ran.all());
    }
    assert_eq!(
        user_count(db.pool()).await,
        before,
        "a refused create writes nothing"
    );
    let events_after: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM security_audit_log WHERE kind = 'account.created'",
    )
    .fetch_one(db.pool())
    .await
    .unwrap();
    assert_eq!(
        events_before, events_after,
        "a refused create writes no account.created event either"
    );
}

// =============================================================================
// trovato install
// =============================================================================

/// A password long enough for the install command's rule, distinct from
/// [`PASSWORD`] so a test cannot pass by accident with the wrong one.
const INSTALL_PASSWORD: &str = "unattended-install-password-1";

async fn site_name(pool: &PgPool) -> String {
    SiteConfig::site_name(pool).await.unwrap()
}

async fn installed(pool: &PgPool) -> bool {
    SiteConfig::is_installed(pool).await.unwrap()
}

/// On a fresh database, `trovato install` leaves the site installed with one
/// administrator who can log in, and a running server no longer redirects
/// `POST /cron/{key}` to the installer (the defect this command fixes: cron
/// never fired on a container stack nobody had opened a browser at).
#[tokio::test]
async fn install_creates_an_administrator_and_cron_runs() {
    // `trovato install` bumps every cache kind on success, the same as `cache
    // clear` with no `--kind`; its own Redis database keeps that bump from
    // reaching the other tests' servers.
    let _redis = IsolatedRedis::claim();
    let db = migrated("install_fresh").await;

    let ran = run(
        &db.url(),
        &[
            "install",
            "--admin-user",
            "install_admin",
            "--admin-mail",
            "admin@example.com",
            "--admin-password-stdin",
            "--site-name",
            "Unattended Site",
        ],
        &format!("{INSTALL_PASSWORD}\n"),
    )
    .await;
    assert_eq!(ran.code, Some(0), "{}", ran.all());
    assert!(
        !ran.all().contains(INSTALL_PASSWORD),
        "the password must never be printed:\n{}",
        ran.all()
    );

    assert!(installed(db.pool()).await, "the site is marked installed");
    assert_eq!(admin_count(db.pool()).await, 1);
    assert_eq!(site_name(db.pool()).await, "Unattended Site");
    assert!(
        password_verifies(db.pool(), "install_admin", INSTALL_PASSWORD).await,
        "the administrator the command created can log in"
    );

    // The defect itself: before an unattended install path existed, every
    // path but /install, /health and /static redirected while the site was
    // not installed, POST /cron/{key} included, so cron never fired on a
    // fresh container with nobody to open the web installer.
    let server = Server::start(&db.url()).await;
    let response = http()
        .post(format!("{}/cron/{CRON_TEST_KEY}", server.base))
        .send()
        .await
        .unwrap();
    assert_eq!(
        response.status(),
        reqwest::StatusCode::OK,
        "cron must run, not redirect to /install, once `trovato install` has run"
    );
    let body: serde_json::Value = response.json().await.unwrap();
    assert!(
        body["status"] == "completed" || body["status"] == "skipped",
        "{body:?}"
    );
    server.stop().await;
}

/// A second run against an already-installed site changes nothing: so the
/// command can sit before `serve` in a container start command on every
/// start, not just the first.
#[tokio::test]
async fn install_a_second_time_is_a_no_op() {
    let _redis = IsolatedRedis::claim();
    let db = migrated("install_twice").await;

    let first = run(
        &db.url(),
        &[
            "install",
            "--admin-user",
            "install_admin",
            "--admin-mail",
            "admin@example.com",
            "--admin-password-stdin",
            "--site-name",
            "First Name",
        ],
        &format!("{INSTALL_PASSWORD}\n"),
    )
    .await;
    assert_eq!(first.code, Some(0), "{}", first.all());

    let second = run(
        &db.url(),
        &[
            "install",
            "--admin-user",
            "someone_else",
            "--admin-mail",
            "someone@example.com",
            "--admin-password-stdin",
            "--site-name",
            "Second Name",
        ],
        &format!("{INSTALL_PASSWORD}\n"),
    )
    .await;
    assert_eq!(second.code, Some(0), "{}", second.all());
    assert!(
        second.stdout.contains("already installed"),
        "{}",
        second.all()
    );

    assert_eq!(
        admin_count(db.pool()).await,
        1,
        "no second administrator from the second run"
    );
    assert_eq!(
        site_name(db.pool()).await,
        "First Name",
        "the second run's site name must not overwrite the first"
    );
    assert!(account(db.pool(), "someone_else").await.is_none());
}

/// A site with an administrator already (the web installer's first step run,
/// or a previous `trovato install` that was interrupted before the site
/// step) completes only the missing step: no second administrator, and the
/// site step runs.
#[tokio::test]
async fn install_completes_a_half_installed_site() {
    let _redis = IsolatedRedis::claim();
    let db = migrated("install_half").await;
    let existing = User::create(
        db.pool(),
        CreateUser {
            name: "existing_admin".to_string(),
            password: INSTALL_PASSWORD.to_string(),
            mail: "existing@example.com".to_string(),
            display_name: String::new(),
        },
    )
    .await
    .unwrap();
    give_administrator(db.pool(), existing.id).await;
    assert!(!installed(db.pool()).await, "the site step has not run yet");

    let ran = run(
        &db.url(),
        &[
            "install",
            "--admin-user",
            "would_be_second_admin",
            "--admin-mail",
            "second@example.com",
            "--admin-password-stdin",
            "--site-name",
            "Completed Site",
        ],
        &format!("{INSTALL_PASSWORD}\n"),
    )
    .await;
    assert_eq!(ran.code, Some(0), "{}", ran.all());
    assert!(
        ran.stdout.contains("An administrator already exists"),
        "{}",
        ran.all()
    );

    assert!(installed(db.pool()).await, "the site step now completes");
    assert_eq!(site_name(db.pool()).await, "Completed Site");
    assert_eq!(
        admin_count(db.pool()).await,
        1,
        "the existing administrator is kept, not duplicated"
    );
    assert!(account(db.pool(), "would_be_second_admin").await.is_none());
    let still_there = account(db.pool(), "existing_admin").await.unwrap();
    assert_eq!(still_there.id, existing.id);
}

/// The same minimum length the web form's password field enforces; refusing
/// it writes nothing.
#[tokio::test]
async fn install_refuses_a_short_password() {
    let _redis = IsolatedRedis::claim();
    let db = migrated("install_short_password").await;

    let ran = run(
        &db.url(),
        &[
            "install",
            "--admin-user",
            "install_admin",
            "--admin-mail",
            "admin@example.com",
            "--admin-password-stdin",
            "--site-name",
            "Unattended Site",
        ],
        "short\n",
    )
    .await;
    assert_ne!(ran.code, Some(0), "{}", ran.all());
    assert!(
        ran.stderr
            .contains("Password must be at least 12 characters."),
        "{}",
        ran.all()
    );
    assert!(!installed(db.pool()).await);
    assert_eq!(admin_count(db.pool()).await, 0);
}

/// Every value the flags take also comes from its environment variable
/// (TROVATO_INSTALL_ADMIN_PASSWORD_FILE for the password, since it is never
/// a bare argument), and a flag that is also given wins over its variable.
#[tokio::test]
async fn install_reads_the_environment_and_flags_win() {
    let _redis = IsolatedRedis::claim();
    let db = migrated("install_env").await;
    let work = TempDir::new("install-env-password-file");
    let password_path = work.0.join("admin-password");
    std::fs::write(&password_path, format!("{INSTALL_PASSWORD}\n")).unwrap();

    let ran = run_with_env(
        &db.url(),
        // --site-name on the command line must win over the environment
        // variable set below.
        &["install", "--site-name", "Flag Wins"],
        "",
        &[
            ("TROVATO_INSTALL_ADMIN_USER", "env_admin"),
            ("TROVATO_INSTALL_ADMIN_MAIL", "env_admin@example.com"),
            (
                "TROVATO_INSTALL_ADMIN_PASSWORD_FILE",
                password_path.to_str().unwrap(),
            ),
            ("TROVATO_INSTALL_SITE_NAME", "Env Site"),
            ("TROVATO_INSTALL_SITE_MAIL", "site@example.com"),
        ],
    )
    .await;
    assert_eq!(ran.code, Some(0), "{}", ran.all());
    assert!(!ran.all().contains(INSTALL_PASSWORD), "{}", ran.all());

    assert!(installed(db.pool()).await);
    assert_eq!(site_name(db.pool()).await, "Flag Wins");
    assert!(
        password_verifies(db.pool(), "env_admin", INSTALL_PASSWORD).await,
        "the administrator named by the environment was created"
    );
}

// =============================================================================
// trovato cache clear, against a running server
// =============================================================================

/// The explicit `CRON_KEY` the served site is given: there is no default.
const CRON_TEST_KEY: &str = "operator-cli-cron-key";

/// A running `trovato serve`.
struct Server {
    child: Child,
    base: String,
    _work: TempDir,
}

impl Server {
    async fn start(database_url: &str) -> Self {
        let work = TempDir::new("serve");
        // The server binds port 0 itself and says which port it got: a port
        // chosen here and released first can be taken by another process
        // before the server binds it.
        let mut child = command(database_url, &work)
            .arg("serve")
            .env("PORT", "0")
            .env("RUST_LOG", "warn,trovato=info")
            // The port is not known until the server has bound it, so the
            // site address cannot name it.
            .env("SITE_URL", "http://localhost:3000")
            .env("CRON_KEY", CRON_TEST_KEY)
            // Long enough that only an invalidation, never the TTL, can
            // explain a fresh read inside this test.
            .env("CACHE_TTL", "3600")
            .env("CACHE_TTL_ITEMS", "3600")
            // Every server here is reached from 127.0.0.1 and the tests run at
            // once, so the per-address sign-in bucket (which counts the
            // installer's site step) would refuse one test for another's
            // posts. The account lockout is unaffected.
            .env("TROVATO_RATE_LIMIT_LOGIN", "1000")
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("spawn trovato serve");
        let stdout = child.stdout.take().expect("piped stdout");
        let port = std::sync::Arc::new(std::sync::atomic::AtomicU16::new(0));
        let seen = port.clone();
        tokio::spawn(async move {
            use tokio::io::AsyncBufReadExt;
            // Bytes, not `lines()`: a line that is not UTF-8 must not stop the
            // draining, or the server would write to a closed pipe.
            let mut reader = tokio::io::BufReader::new(stdout);
            let mut raw = Vec::new();
            loop {
                raw.clear();
                if !matches!(reader.read_until(b'\n', &mut raw).await, Ok(n) if n > 0) {
                    break;
                }
                let line = String::from_utf8_lossy(&raw);
                if line.contains("Server listening")
                    && let Some(port) = bound_port(&line)
                {
                    seen.store(port, std::sync::atomic::Ordering::SeqCst);
                }
            }
        });
        let mut server = Self {
            child,
            base: String::new(),
            _work: work,
        };
        let deadline = Instant::now() + Duration::from_secs(180);
        loop {
            if let Ok(Some(exit)) = server.child.try_wait() {
                panic!("trovato serve exited ({exit}) before it was ready");
            }
            let bound = port.load(std::sync::atomic::Ordering::SeqCst);
            if bound != 0 && server.base.is_empty() {
                server.base = format!("http://127.0.0.1:{bound}");
            }
            if server.base.is_empty() {
                assert!(Instant::now() < deadline, "server never reported its port");
                tokio::time::sleep(Duration::from_millis(50)).await;
                continue;
            }
            if server.get("/health/ready").await.map(|(s, _)| s) == Some(200) {
                return server;
            }
            assert!(Instant::now() < deadline, "server never became ready");
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    }

    async fn get(&self, path: &str) -> Option<(u16, String)> {
        let response = http()
            .get(format!("{}{path}", self.base))
            .send()
            .await
            .ok()?;
        let status = response.status().as_u16();
        Some((status, response.text().await.unwrap_or_default()))
    }

    async fn page(&self, path: &str) -> String {
        let (status, body) = self.get(path).await.expect("server answers");
        assert_eq!(status, 200, "GET {path}:\n{body}");
        body
    }

    /// Submit the form served at `path` as a browser would: GET it for its
    /// `_token`, its `_form_build_id` and the session cookie holding the
    /// token, then POST `fields` with them, following no redirect, so the
    /// caller reads the status the handler itself answered with.
    async fn post_form(&self, path: &str, fields: &[(&str, &str)]) -> u16 {
        let (hidden, cookies) = self.form(path, "").await;
        self.submit(path, &cookies, &hidden, fields).await
    }

    /// GET the form at `path` with `cookies`: its hidden `_token` and
    /// `_form_build_id`, as the pairs a browser posts back (those it has),
    /// and the cookies to send back, updated by any the answer set. The
    /// session cookie is `Secure`, which a cookie store would not send back
    /// over plain HTTP, so it is carried by hand.
    async fn form(&self, path: &str, cookies: &str) -> (Vec<(String, String)>, String) {
        let page = http()
            .get(format!("{}{path}", self.base))
            .header("cookie", cookies)
            .send()
            .await
            .expect("get the form");
        let set: Vec<String> = page
            .headers()
            .get_all("set-cookie")
            .iter()
            .filter_map(|v| v.to_str().ok())
            .filter_map(|v| v.split(';').next())
            .map(str::to_string)
            .collect();
        let jar = if set.is_empty() {
            cookies.to_string()
        } else {
            set.join("; ")
        };
        let html = page.text().await.expect("the form's body");
        let hidden = ["_token", "_form_build_id"]
            .into_iter()
            .filter_map(|name| {
                let marker = format!("name=\"{name}\" value=\"");
                let value = html
                    .find(&marker)
                    .map(|at| &html[at + marker.len()..])
                    .and_then(|rest| rest.split('"').next())?;
                Some((name.to_string(), value.to_string()))
            })
            .collect();
        (hidden, jar)
    }

    /// POST `fields` and the form's `hidden` fields to `path` with
    /// `cookies`, following no redirect.
    async fn submit(
        &self,
        path: &str,
        cookies: &str,
        hidden: &[(String, String)],
        fields: &[(&str, &str)],
    ) -> u16 {
        self.submit_page(path, cookies, hidden, fields).await.0
    }

    /// [`Self::submit`], with the page the server answered.
    async fn submit_page(
        &self,
        path: &str,
        cookies: &str,
        hidden: &[(String, String)],
        fields: &[(&str, &str)],
    ) -> (u16, String) {
        let mut body: Vec<(&str, &str)> = hidden
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        body.extend_from_slice(fields);
        let answer = http()
            .post(format!("{}{path}", self.base))
            .header("cookie", cookies)
            .form(&body)
            .send()
            .await
            .expect("post");
        let status = answer.status().as_u16();
        (status, answer.text().await.unwrap_or_default())
    }

    async fn stop(mut self) {
        let _ = self.child.start_kill();
        let _ = tokio::time::timeout(Duration::from_secs(30), self.child.wait()).await;
    }
}

/// The port in the `bound=<address>:<port>` field of the server's startup
/// line, which may be wrapped in colour codes.
fn bound_port(line: &str) -> Option<u16> {
    let mut plain = String::new();
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            for next in chars.by_ref() {
                if next.is_ascii_alphabetic() {
                    break;
                }
            }
        } else {
            plain.push(c);
        }
    }
    let rest = plain.split("bound=").nth(1)?;
    let address: String = rest
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == '.' || *c == ':')
        .collect();
    address.rsplit(':').next()?.parse().ok()
}

/// A client for the test's own `trovato serve`, with the process TLS provider
/// installed first (see [`migrated`]).
fn http() -> reqwest::Client {
    trovato_kernel::tls::install_crypto_provider();
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(30))
        .build()
        .unwrap()
}

/// A published page, written straight to the database.
async fn seed_page(pool: &PgPool, title: &str) -> Uuid {
    let id = Uuid::now_v7();
    let now = chrono::Utc::now().timestamp();
    sqlx::query(
        "INSERT INTO item (id, type, title, author_id, status, created, changed, promote, \
         sticky, fields, language) \
         VALUES ($1, 'page', $2, '00000000-0000-0000-0000-000000000000', 1, $3, $3, 0, 0, \
         '{}'::jsonb, 'en')",
    )
    .bind(id)
    .bind(title)
    .bind(now)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO item_revision (id, item_id, title, author_id, status, created, fields, log) \
         VALUES ($1, $2, $3, '00000000-0000-0000-0000-000000000000', 1, $4, '{}'::jsonb, 'seed')",
    )
    .bind(Uuid::now_v7())
    .bind(id)
    .bind(title)
    .bind(now)
    .execute(pool)
    .await
    .unwrap();
    id
}

/// Retitle an item behind every server's back.
async fn retitle(pool: &PgPool, id: Uuid, title: &str) {
    sqlx::query("UPDATE item SET title = $2 WHERE id = $1")
        .bind(id)
        .bind(title)
        .execute(pool)
        .await
        .unwrap();
}

/// The first request made after a command has returned shows `needle`. Not
/// retried: a command that returned while a server still held a copy one poll
/// from being dropped fails here.
async fn first_request_shows(server: &Server, path: &str, needle: &str) {
    let body = server.page(path).await;
    assert!(
        body.contains(needle),
        "the first request after the command must show {needle:?}"
    );
}

#[tokio::test]
async fn cache_clear_makes_a_running_server_serve_a_direct_write() {
    let _redis = IsolatedRedis::claim();
    let db = migrated("cli_cache_clear").await;
    sqlx::query(
        "INSERT INTO site_config (tenant_id, key, value) \
         VALUES ($1, 'installed', 'true'::jsonb) \
         ON CONFLICT (tenant_id, key) DO UPDATE SET value = EXCLUDED.value",
    )
    .bind(trovato_kernel::models::tenant::DEFAULT_TENANT_ID)
    .execute(db.pool())
    .await
    .unwrap();
    let id = seed_page(db.pool(), "Title before the write").await;
    let path = format!("/item/{id}");

    let server = Server::start(&db.url()).await;
    assert!(server.page(&path).await.contains("Title before the write"));

    // A write the server does not hear about: its cached item still serves.
    retitle(db.pool(), id, "Title after the write").await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    let stale = server.page(&path).await;
    assert!(
        stale.contains("Title before the write") && !stale.contains("Title after the write"),
        "the server serves its cached item until told (the premise of this test)"
    );

    // A kind other than items leaves the item cached.
    let other = run(&db.url(), &["cache", "clear", "--kind", "menus"], "").await;
    assert_eq!(other.code, Some(0), "{}", other.all());
    assert!(
        server.page(&path).await.contains("Title before the write"),
        "--kind menus must not clear items"
    );

    let ran = run(&db.url(), &["cache", "clear"], "").await;
    assert_eq!(ran.code, Some(0), "{}", ran.all());
    first_request_shows(&server, &path, "Title after the write").await;

    // Naming the kind does it too.
    retitle(db.pool(), id, "Title after the second write").await;
    let named = run(&db.url(), &["cache", "clear", "--kind", "items"], "").await;
    assert_eq!(named.code, Some(0), "{}", named.all());
    first_request_shows(&server, &path, "Title after the second write").await;

    server.stop().await;
}

#[tokio::test]
async fn cache_clear_refuses_an_unknown_kind() {
    let db = migrated("cli_cache_kind").await;
    let ran = run(&db.url(), &["cache", "clear", "--kind", "no_such_kind"], "").await;
    assert_ne!(ran.code, Some(0), "{}", ran.all());
    assert!(
        ran.stderr.contains("items"),
        "lists the kinds:\n{}",
        ran.all()
    );
}

/// What the tests that used to take one mutex relied on it for: a command that
/// bumps cache generations in one test never reaches another test's running
/// server. Two tests run at once with a database of their own each; the one
/// with a server holds a cached item, the other clears every cache. With
/// `B575D_SHARED_REDIS=1` both share Redis, the clear reaches the server, and
/// the stale read below fails.
#[tokio::test]
async fn a_bump_in_one_test_never_reaches_another_tests_server() {
    let redis_a = IsolatedRedis::claim();
    let db_a = migrated("cli_iso_a").await;
    sqlx::query(
        "INSERT INTO site_config (tenant_id, key, value) \
         VALUES ($1, 'installed', 'true'::jsonb) \
         ON CONFLICT (tenant_id, key) DO UPDATE SET value = EXCLUDED.value",
    )
    .bind(trovato_kernel::models::tenant::DEFAULT_TENANT_ID)
    .execute(db_a.pool())
    .await
    .unwrap();
    let id = seed_page(db_a.pool(), "Isolated title before").await;
    let path = format!("/item/{id}");
    let server = Server::start(&db_a.url()).await;
    assert!(server.page(&path).await.contains("Isolated title before"));

    // The other test: its own Redis database and scratch site, and a clear of
    // every kind, which bumps each counter in the Redis it was given.
    let redis_b = IsolatedRedis::claim();
    // Not `assert_ne!`: its message would print both URLs, which can carry a
    // password. With `B575D_SHARED_REDIS` the two are one on purpose.
    if std::env::var_os("B575D_SHARED_REDIS").is_none() {
        assert!(
            redis_a.url != redis_b.url,
            "each claim is a database of its own"
        );
    }
    let db_b = migrated("cli_iso_b").await;
    for args in [
        &["cache", "clear"][..],
        &["cache", "clear", "--kind", "items"][..],
    ] {
        let ran = run(&db_b.url(), args, "").await;
        assert_eq!(ran.code, Some(0), "{}", ran.all());
    }

    // A write the server hears nothing about. Each clear above returned only
    // after the cache settle window (several poll intervals), so a bump meant
    // for this server has already arrived if one were going to.
    retitle(db_a.pool(), id, "Isolated title after").await;
    let page = server.page(&path).await;
    assert!(
        page.contains("Isolated title before") && !page.contains("Isolated title after"),
        "another test's cache clear must not reach this server"
    );

    // The control: a clear in the server's own Redis does reach it.
    redis_a.activate();
    let ran = run(&db_a.url(), &["cache", "clear"], "").await;
    assert_eq!(ran.code, Some(0), "{}", ran.all());
    first_request_shows(&server, &path, "Isolated title after").await;

    server.stop().await;
    drop(redis_b);
}

/// The search settings are the one `site_config` value cached in Redis rather
/// than in a server's memory, so no generation reaches them: clearing
/// `site_config` drops that copy too, and a hand edit is read at once.
#[tokio::test]
async fn cache_clear_drops_the_shared_search_settings() {
    use trovato_kernel::cache::CacheLayer;
    use trovato_kernel::search::settings::SearchSettings;
    let _redis = IsolatedRedis::claim();

    let db = migrated("cli_cache_search").await;
    let redis = redis::Client::open(redis_url()).unwrap();
    let cache = CacheLayer::new(redis, Default::default());
    let write = |per_page: u32| {
        let pool = db.pool().clone();
        async move {
            let settings = SearchSettings {
                results_per_page: per_page,
                ..Default::default()
            };
            sqlx::query(
                "INSERT INTO site_config (tenant_id, key, value) VALUES ($1, 'search', $2) \
                 ON CONFLICT (tenant_id, key) DO UPDATE SET value = EXCLUDED.value",
            )
            .bind(trovato_kernel::models::tenant::DEFAULT_TENANT_ID)
            .bind(serde_json::to_value(&settings).unwrap())
            .execute(&pool)
            .await
            .unwrap();
        }
    };

    write(17).await;
    let ran = run(&db.url(), &["cache", "clear", "--kind", "site_config"], "").await;
    assert_eq!(ran.code, Some(0), "{}", ran.all());
    assert_eq!(
        SearchSettings::load(db.pool(), &cache)
            .await
            .results_per_page,
        17
    );

    // Written behind the cache's back: the cached copy still answers.
    write(23).await;
    assert_eq!(
        SearchSettings::load(db.pool(), &cache)
            .await
            .results_per_page,
        17
    );

    // Another kind leaves it; site_config (or every kind) drops it.
    let other = run(&db.url(), &["cache", "clear", "--kind", "items"], "").await;
    assert_eq!(other.code, Some(0), "{}", other.all());
    assert_eq!(
        SearchSettings::load(db.pool(), &cache)
            .await
            .results_per_page,
        17
    );
    let ran = run(&db.url(), &["cache", "clear"], "").await;
    assert_eq!(ran.code, Some(0), "{}", ran.all());
    assert_eq!(
        SearchSettings::load(db.pool(), &cache)
            .await
            .results_per_page,
        23
    );

    // Leave no copy of this scratch site's settings for another test to read.
    let ran = run(&db.url(), &["cache", "clear", "--kind", "site_config"], "").await;
    assert_eq!(ran.code, Some(0), "{}", ran.all());
}

// =============================================================================
// The installer's admin-account step, against a running server
// =============================================================================

/// `POST /install/admin` makes the site's first account exactly as the admin
/// "Add user" form and `trovato user create` do, down to the security event:
/// one `account.created` naming the installer as the path, the account
/// starting active, and no authenticated operator to name (no site has run
/// yet), so `details.by` says `"operator"`.
#[tokio::test]
async fn installer_admin_step_audits_account_created() {
    // The installer's forms are rate limited per client in Redis: a Redis of
    // its own keeps another test, or another process, from spending the allowance.
    let _redis = IsolatedRedis::claim();
    let db = migrated("cli_installer").await;
    let server = Server::start(&db.url()).await;

    let status = server
        .post_form(
            "/install/admin",
            &[
                ("username", "installer_admin"),
                ("email", "installer_admin@example.com"),
                ("password", PASSWORD),
                ("password_confirm", PASSWORD),
            ],
        )
        .await;
    assert_eq!(status, 303, "the installer must accept the admin form");

    let admin = account(db.pool(), "installer_admin")
        .await
        .expect("the installer's admin account exists");
    assert_eq!(admin.status, 1);
    assert!(admin.is_admin);
    assert!(
        holds_role_named(db.pool(), admin.id, "administrator").await,
        "the web installer gives the account the administrator role"
    );

    let details: serde_json::Value = sqlx::query_scalar(
        "SELECT details FROM security_audit_log WHERE kind = 'account.created' AND user_id = $1",
    )
    .bind(admin.id)
    .fetch_one(db.pool())
    .await
    .expect("account.created is audited");
    assert_eq!(
        account_created_count(db.pool(), admin.id).await,
        1,
        "exactly one account.created"
    );
    assert_eq!(details["path"], "installer");
    assert_eq!(details["active"], true);
    assert_eq!(details["by"], "operator");

    server.stop().await;
}

/// The installer's forms carry a CSRF token and refuse a post without it, and
/// the site step, which finishes the installation, belongs to the session that
/// created the administrator: another session is asked to sign in as that
/// administrator first (B83b).
#[tokio::test]
async fn installer_forms_check_csrf_and_the_site_step_belongs_to_the_admin() {
    // The installer's forms are rate limited per client in Redis: a Redis of
    // its own keeps another test, or another process, from spending the allowance.
    let _redis = IsolatedRedis::claim();
    let db = migrated("cli_installer_csrf").await;
    let server = Server::start(&db.url()).await;
    let admin_fields = [
        ("username", "installer_csrf"),
        ("email", "installer_csrf@example.com"),
        ("password", PASSWORD),
        ("password_confirm", PASSWORD),
    ];

    // No token: refused, and nothing written.
    let status = server
        .submit("/install/admin", "", &[], &admin_fields)
        .await;
    assert_eq!(status, 400, "an admin post without a token is refused");
    assert!(
        account(db.pool(), "installer_csrf").await.is_none(),
        "a refused post creates no account"
    );

    // The forms are built by the form pipeline (B83c): the token without the
    // form's build id is refused as expired, and nothing written either.
    let (hidden, owner) = server.form("/install/admin", "").await;
    let token_only: Vec<(String, String)> = hidden
        .iter()
        .filter(|(k, _)| k == "_token")
        .cloned()
        .collect();
    assert_eq!(token_only.len(), 1, "the admin form carries a _token");
    let status = server
        .submit("/install/admin", &owner, &token_only, &admin_fields)
        .await;
    assert_eq!(status, 400, "a post without _form_build_id is refused");
    assert!(account(db.pool(), "installer_csrf").await.is_none());

    // A mismatched confirmation is shown again, the message on its field.
    let (hidden, owner) = server.form("/install/admin", &owner).await;
    let (status, page) = server
        .submit_page(
            "/install/admin",
            &owner,
            &hidden,
            &[
                ("username", "installer_csrf"),
                ("email", "installer_csrf@example.com"),
                ("password", PASSWORD),
                ("password_confirm", "not-the-same-password"),
            ],
        )
        .await;
    assert_eq!(status, 200, "the form is shown again with its error");
    assert!(page.contains(r#"<form id="install_admin_form""#), "{page}");
    assert!(page.contains("Passwords do not match"), "{page}");
    assert!(
        page.contains(r#"id="password_confirm""#) && page.contains(r#"aria-invalid="true""#),
        "the confirmation field is marked invalid: {page}"
    );
    assert!(
        page.contains(r#"value="installer_csrf""#)
            && page.contains(r#"value="installer_csrf@example.com""#),
        "the name and address come back as typed: {page}"
    );
    assert!(
        !page.contains("not-the-same-password"),
        "a password is never shown again"
    );
    assert!(account(db.pool(), "installer_csrf").await.is_none());

    // The browser that creates the administrator.
    let (token, owner) = server.form("/install/admin", &owner).await;
    assert!(
        token.iter().any(|(k, _)| k == "_form_build_id"),
        "the admin form is a pipeline form"
    );
    let status = server
        .submit("/install/admin", &owner, &token, &admin_fields)
        .await;
    assert_eq!(status, 303, "the admin form as served is accepted");

    // A second browser reaching the site step is asked to sign in, and is
    // refused without the administrator's password.
    let (token, stranger) = server.form("/install/site", "").await;
    let (_, page) = server.get("/install/site").await.unwrap();
    assert!(
        page.contains("name=\"admin_name\""),
        "another session is asked for the administrator"
    );
    let (status, page) = server
        .submit_page(
            "/install/site",
            &stranger,
            &token,
            &[
                ("site_name", "Hijacked"),
                ("site_slogan", "Kept slogan"),
                ("admin_name", "installer_csrf"),
            ],
        )
        .await;
    assert_eq!(status, 200, "the form is shown again with its error");
    assert!(
        page.contains(r#"value="Hijacked""#)
            && page.contains(r#"value="Kept slogan""#)
            && page.contains(r#"value="installer_csrf""#),
        "the site fields come back as typed: {page}"
    );
    assert!(
        !trovato_kernel::models::SiteConfig::is_installed(db.pool())
            .await
            .unwrap(),
        "a stranger cannot finish the installation"
    );

    // The session that created the administrator finishes it, no sign in.
    let (token, owner) = server.form("/install/site", &owner).await;
    let status = server
        .submit(
            "/install/site",
            &owner,
            &token,
            &[("site_name", "Installed")],
        )
        .await;
    assert_eq!(
        status, 303,
        "the administrator's session finishes the install"
    );
    assert!(
        trovato_kernel::models::SiteConfig::is_installed(db.pool())
            .await
            .unwrap()
    );

    server.stop().await;
}

/// A name unique to this run, so a lockout left in the shared Redis by an
/// earlier run cannot reach this one.
fn unique_name(prefix: &str) -> String {
    format!("{prefix}_{}", &Uuid::now_v7().simple().to_string()[24..])
}

/// The number of administrators, the anonymous account aside.
async fn admin_count(pool: &PgPool) -> i64 {
    sqlx::query_scalar(
        "SELECT COUNT(DISTINCT u.id) FROM users u JOIN user_roles ur ON ur.user_id = u.id \
         JOIN roles r ON r.id = ur.role_id \
         WHERE r.is_admin AND u.id != '00000000-0000-0000-0000-000000000000'",
    )
    .fetch_one(pool)
    .await
    .unwrap()
}

/// Submissions of the administrator form that arrive together create one
/// administrator, not one each: hashing the password leaves a wide gap
/// between seeing no administrator and writing one.
#[tokio::test]
async fn concurrent_installer_admin_submissions_create_one_administrator() {
    // The installer's forms are rate limited per client in Redis: a Redis of
    // its own keeps another test, or another process, from spending the allowance.
    let _redis = IsolatedRedis::claim();
    let db = migrated("cli_installer_race").await;
    let server = Server::start(&db.url()).await;

    // Every form is loaded before any is submitted: a page loaded after
    // another submission had already created the administrator is the site
    // form, and posting its token to the admin step is refused, as it should
    // be. The race under test is between submissions, not page loads.
    let load = |n: usize| {
        let server = &server;
        async move {
            let name = unique_name(&format!("racer{n}"));
            let (token, cookies) = server.form("/install/admin", "").await;
            (name, token, cookies)
        }
    };
    let forms = tokio::join!(load(0), load(1), load(2), load(3), load(4), load(5));
    let submit = |(name, token, cookies): (String, Vec<(String, String)>, String)| {
        let server = &server;
        async move {
            let mail = format!("{name}@example.com");
            server
                .submit(
                    "/install/admin",
                    &cookies,
                    &token,
                    &[
                        ("username", name.as_str()),
                        ("email", mail.as_str()),
                        ("password", PASSWORD),
                        ("password_confirm", PASSWORD),
                    ],
                )
                .await
        }
    };
    let statuses = tokio::join!(
        submit(forms.0),
        submit(forms.1),
        submit(forms.2),
        submit(forms.3),
        submit(forms.4),
        submit(forms.5)
    );
    for status in [
        statuses.0, statuses.1, statuses.2, statuses.3, statuses.4, statuses.5,
    ] {
        assert_eq!(status, 303, "every submission goes on to the site step");
    }
    assert_eq!(
        admin_count(db.pool()).await,
        1,
        "concurrent submissions create exactly one administrator"
    );

    server.stop().await;
}

/// A session that did not create the administrator finishes the installation
/// by signing in as them on the site form: a wrong password is refused, the
/// right one is accepted. Wrong passwords count toward the same lockout as the
/// sign-in form, so after five, even the right one is refused for a while.
#[tokio::test]
async fn the_installer_site_step_signs_in_another_session_under_the_lockout() {
    // The installer's forms are rate limited per client in Redis: a Redis of
    // its own keeps another test, or another process, from spending the allowance.
    let _redis = IsolatedRedis::claim();
    let db = migrated("cli_installer_signin").await;
    let server = Server::start(&db.url()).await;
    let name = unique_name("inst_admin");
    let mail = format!("{name}@example.com");
    let status = server
        .post_form(
            "/install/admin",
            &[
                ("username", name.as_str()),
                ("email", mail.as_str()),
                ("password", PASSWORD),
                ("password_confirm", PASSWORD),
            ],
        )
        .await;
    assert_eq!(status, 303);

    let attempt = |password: &'static str| {
        let (server, name) = (&server, name.clone());
        async move {
            let (token, cookies) = server.form("/install/site", "").await;
            server
                .submit(
                    "/install/site",
                    &cookies,
                    &token,
                    &[
                        ("site_name", "Signed in"),
                        ("admin_name", name.as_str()),
                        ("admin_password", password),
                    ],
                )
                .await
        }
    };
    let installed = || async {
        trovato_kernel::models::SiteConfig::is_installed(db.pool())
            .await
            .unwrap()
    };

    // A wrong password is refused, and an administrator who knows theirs
    // finishes from any browser.
    assert_eq!(attempt("not-the-password").await, 200);
    assert!(!installed().await, "a wrong password does not finish");
    assert_eq!(attempt(PASSWORD).await, 303, "the right password finishes");
    assert!(installed().await);
    server.stop().await;

    // A second site, where the password is guessed instead.
    let db = migrated("cli_installer_lockout").await;
    let server = Server::start(&db.url()).await;
    let name = unique_name("inst_locked");
    let mail = format!("{name}@example.com");
    let status = server
        .post_form(
            "/install/admin",
            &[
                ("username", name.as_str()),
                ("email", mail.as_str()),
                ("password", PASSWORD),
                ("password_confirm", PASSWORD),
            ],
        )
        .await;
    assert_eq!(status, 303);
    let attempt = |password: &'static str| {
        let (server, name) = (&server, name.clone());
        async move {
            let (token, cookies) = server.form("/install/site", "").await;
            server
                .submit(
                    "/install/site",
                    &cookies,
                    &token,
                    &[
                        ("site_name", "Guessed"),
                        ("admin_name", name.as_str()),
                        ("admin_password", password),
                    ],
                )
                .await
        }
    };
    for guess in [
        "guess-one",
        "guess-two",
        "guess-three",
        "guess-four",
        "guess-five",
    ] {
        assert_eq!(attempt(guess).await, 200, "a wrong guess is refused");
    }
    assert_eq!(
        attempt(PASSWORD).await,
        200,
        "after five wrong guesses even the right password is refused"
    );
    assert!(
        !trovato_kernel::models::SiteConfig::is_installed(db.pool())
            .await
            .unwrap(),
        "the locked out guesser did not finish the installation"
    );
    server.stop().await;
}

/// A grant that fails after the account is written (here a trigger refusing one
/// role; in life a role deleted between lookup and grant) cannot be retried by
/// running the command again, which now refuses the taken name. The command
/// grants what it can, exits 1, and prints the commands that finish the job.
#[tokio::test]
async fn user_create_says_how_to_finish_a_failed_role_grant() {
    let db = migrated("cli_user_grant").await;
    for name in ["cli_good", "cli_refused"] {
        sqlx::query("INSERT INTO roles (id, name) VALUES ($1, $2)")
            .bind(Uuid::now_v7())
            .bind(name)
            .execute(db.pool())
            .await
            .unwrap();
    }
    sqlx::raw_sql(
        "CREATE FUNCTION refuse_cli_refused() RETURNS trigger LANGUAGE plpgsql AS $$ \
         BEGIN \
           IF (SELECT name FROM roles WHERE id = NEW.role_id) = 'cli_refused' THEN \
             RAISE EXCEPTION 'grant refused for this test'; \
           END IF; \
           RETURN NEW; \
         END $$; \
         CREATE TRIGGER refuse_cli_refused BEFORE INSERT ON user_roles \
           FOR EACH ROW EXECUTE FUNCTION refuse_cli_refused();",
    )
    .execute(db.pool())
    .await
    .unwrap();

    let ran = run(
        &db.url(),
        &[
            "user",
            "create",
            "cli_erin",
            "--mail",
            "erin@example.com",
            "--role",
            "cli_refused",
            "--role",
            "cli_good",
        ],
        &format!("{PASSWORD}\n"),
    )
    .await;
    assert_eq!(ran.code, Some(1), "{}", ran.all());
    assert!(
        ran.stderr.contains("User 'cli_erin'")
            && ran.stderr.contains("was created")
            && ran
                .stderr
                .contains("trovato user role-add cli_erin cli_refused"),
        "says what exists and how to finish:\n{}",
        ran.all()
    );
    assert!(
        !ran.stderr.contains("role-add cli_erin cli_good"),
        "a role that was granted is not listed as missing:\n{}",
        ran.all()
    );

    // The grant after the failed one was still made.
    let erin = account(db.pool(), "cli_erin")
        .await
        .expect("account exists");
    let roles: Vec<String> = sqlx::query_scalar(
        "SELECT r.name FROM roles r JOIN user_roles ur ON ur.role_id = r.id WHERE ur.user_id = $1",
    )
    .bind(erin.id)
    .fetch_all(db.pool())
    .await
    .unwrap();
    assert_eq!(roles, vec!["cli_good".to_string()]);

    // And the printed command finishes it.
    sqlx::raw_sql("DROP TRIGGER refuse_cli_refused ON user_roles")
        .execute(db.pool())
        .await
        .unwrap();
    let finish = run(
        &db.url(),
        &["user", "role-add", "cli_erin", "cli_refused"],
        "",
    )
    .await;
    assert_eq!(finish.code, Some(0), "{}", finish.all());
}

// =============================================================================
// trovato import: the last active superuser
// =============================================================================

/// Deliberately a scratch database of its own, not the suite's shared
/// fixture: the refusal depends on how many active administrators the whole
/// site has, and `account_deletion_test.rs`'s own last-administrator test
/// already explains why a shared, concurrently used database cannot be made
/// to hold that count still for a test.
#[tokio::test]
async fn import_delete_refuses_the_site_s_last_active_superuser() {
    let _redis = IsolatedRedis::claim();
    let db = migrated("cli_import_last_admin").await;

    let first = Uuid::now_v7();
    let second = Uuid::now_v7();
    for (id, name) in [(first, "cli_admin_one"), (second, "cli_admin_two")] {
        sqlx::query(
            "INSERT INTO users (id, name, pass, mail, status, created) \
             VALUES ($1, $2, 'x', $3, 1, NOW())",
        )
        .bind(id)
        .bind(name)
        .bind(format!("{name}@example.com"))
        .execute(db.pool())
        .await
        .unwrap();
        give_administrator(db.pool(), id).await;
    }

    let delete_line =
        |id: Uuid| format!("{{\"type\":\"delete\",\"kind\":\"user\",\"id\":\"{id}\"}}\n");

    // One of two active superusers: the site can still administer itself
    // afterward, so the import succeeds.
    let ran = run(&db.url(), &["import", "-"], &delete_line(first)).await;
    assert_eq!(ran.code, Some(0), "{}", ran.all());
    assert!(account(db.pool(), "cli_admin_one").await.is_none());

    // The other: now the site's only one.
    let ran = run(&db.url(), &["import", "-"], &delete_line(second)).await;
    assert_ne!(ran.code, Some(0), "{}", ran.all());
    assert!(
        ran.all()
            .contains("no active user holding an administrator role"),
        "{}",
        ran.all()
    );
    assert!(
        account(db.pool(), "cli_admin_two").await.is_some(),
        "nothing was written"
    );
}

/// A password typed at a terminal is not shown on it.
///
/// The command runs on a pseudo-terminal with echo on, as a shell leaves it;
/// the test waits for the prompt, types the password, and reads back
/// everything the terminal displayed.
#[cfg(unix)]
#[tokio::test]
async fn user_create_does_not_echo_a_typed_password() {
    use std::io::{Read, Write};
    use std::sync::{Arc, Mutex};

    let db = migrated("cli_user_tty").await;
    let master =
        rustix::pty::openpt(rustix::pty::OpenptFlags::RDWR | rustix::pty::OpenptFlags::NOCTTY)
            .unwrap();
    rustix::pty::grantpt(&master).unwrap();
    rustix::pty::unlockpt(&master).unwrap();
    let slave_path = rustix::pty::ptsname(&master, Vec::new()).unwrap();
    let slave = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(slave_path.to_str().unwrap())
        .unwrap();
    let attrs = rustix::termios::tcgetattr(&slave).unwrap();
    assert!(
        attrs
            .local_modes
            .contains(rustix::termios::LocalModes::ECHO),
        "the terminal starts with echo on"
    );

    let work = TempDir::new("cli-tty");
    let mut child = command(&db.url(), &work)
        .args(["user", "create", "cli_tty", "--mail", "tty@example.com"])
        .stdin(Stdio::from(slave.try_clone().unwrap()))
        .stdout(Stdio::from(slave.try_clone().unwrap()))
        .stderr(Stdio::from(slave.try_clone().unwrap()))
        .spawn()
        .expect("spawn trovato");
    drop(slave);

    let mut master = std::fs::File::from(master);
    let mut writer = master.try_clone().unwrap();
    let transcript = Arc::new(Mutex::new(Vec::<u8>::new()));
    let sink = transcript.clone();
    std::thread::spawn(move || {
        let mut buf = [0u8; 4096];
        while let Ok(n) = master.read(&mut buf) {
            if n == 0 {
                break;
            }
            sink.lock().unwrap().extend_from_slice(&buf[..n]);
        }
    });
    let shown = || String::from_utf8_lossy(&transcript.lock().unwrap()).to_string();

    let deadline = Instant::now() + Duration::from_secs(60);
    while !shown().contains("Password:") {
        assert!(
            Instant::now() < deadline,
            "no password prompt on the terminal:\n{}",
            shown()
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    writer
        .write_all(format!("{PASSWORD}\n").as_bytes())
        .unwrap();

    let status = tokio::time::timeout(Duration::from_secs(120), child.wait())
        .await
        .expect("the command finishes")
        .unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;
    let shown = shown();
    assert!(status.success(), "{status}:\n{shown}");
    assert!(
        !shown.contains(PASSWORD),
        "the typed password was shown on the terminal:\n{shown}"
    );
    assert!(shown.contains("Created active user 'cli_tty'"), "{shown}");
    assert!(password_verifies(db.pool(), "cli_tty", PASSWORD).await);
}

/// A pseudo-terminal, with echo on as a shell leaves it, and the path to its
/// slave side (reopening it afterwards reads the pty's termios back without
/// needing to keep a slave file descriptor of our own open).
#[cfg(unix)]
fn open_pty() -> (std::fs::File, std::fs::File, PathBuf) {
    let master =
        rustix::pty::openpt(rustix::pty::OpenptFlags::RDWR | rustix::pty::OpenptFlags::NOCTTY)
            .unwrap();
    rustix::pty::grantpt(&master).unwrap();
    rustix::pty::unlockpt(&master).unwrap();
    let slave_path = PathBuf::from(
        rustix::pty::ptsname(&master, Vec::new())
            .unwrap()
            .to_str()
            .unwrap(),
    );
    let slave = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&slave_path)
        .unwrap();
    let attrs = rustix::termios::tcgetattr(&slave).unwrap();
    assert!(
        attrs
            .local_modes
            .contains(rustix::termios::LocalModes::ECHO),
        "the terminal starts with echo on"
    );
    (std::fs::File::from(master), slave, slave_path)
}

/// Starts `trovato user create` on a pty and returns it once the password
/// prompt has reached the terminal, along with everything the terminal has
/// shown so far (shared with the caller, who keeps reading it).
#[cfg(unix)]
async fn user_create_waiting_for_password(
    db: &ScratchDb,
    work: &TempDir,
    slave: std::fs::File,
    master: std::fs::File,
) -> (
    Child,
    std::fs::File,
    std::sync::Arc<std::sync::Mutex<Vec<u8>>>,
) {
    use std::io::Read;
    use std::sync::{Arc, Mutex};

    let mut cmd = command(&db.url(), work);
    cmd.args(["user", "create", "cli_tty", "--mail", "tty@example.com"])
        .stdin(Stdio::from(slave.try_clone().unwrap()))
        .stdout(Stdio::from(slave.try_clone().unwrap()))
        .stderr(Stdio::from(slave.try_clone().unwrap()));
    // SAFETY: `setsid` and the `ioctl` only touch the child's own session and
    // its already-redirected stdin (tokio dup2s stdio before running this),
    // not any memory shared with the parent. Without this, the pty has no
    // foreground process group, so the interrupt character typed into it
    // (`interrupted_password_prompt::interrupt_character`) has nowhere to
    // deliver `SIGINT` to.
    unsafe {
        cmd.pre_exec(|| {
            if libc::setsid() == -1 {
                return Err(std::io::Error::last_os_error());
            }
            if libc::ioctl(0, libc::TIOCSCTTY as _, 0) == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let child = cmd.spawn().expect("spawn trovato");
    drop(slave);

    let mut reader = master.try_clone().unwrap();
    let transcript = Arc::new(Mutex::new(Vec::<u8>::new()));
    let sink = transcript.clone();
    std::thread::spawn(move || {
        let mut buf = [0u8; 4096];
        while let Ok(n) = reader.read(&mut buf) {
            if n == 0 {
                break;
            }
            sink.lock().unwrap().extend_from_slice(&buf[..n]);
        }
    });

    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let shown = String::from_utf8_lossy(&transcript.lock().unwrap()).to_string();
        if shown.contains("Password:") {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "no password prompt on the terminal:\n{shown}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    (child, master, transcript)
}

/// Interrupting the password prompt leaves the terminal exactly as it was
/// (B224): echo on, as the shell left it, not off as the read had set it to
/// answer the prompt without showing what was typed.
///
/// Three ways a shell delivers that interruption, each its own case: a signal
/// sent directly (`kill`, as `SIGINT` or `SIGTERM` reach a foreground
/// process), and the interrupt character typed at the terminal itself, which
/// the pty's own line discipline turns into `SIGINT` before `trovato` ever
/// sees a byte of it — the path a person pressing Ctrl-C actually takes.
#[cfg(unix)]
mod interrupted_password_prompt {
    use super::*;

    async fn assert_restores_terminal(
        label: &str,
        interrupt: impl FnOnce(&Child, &std::fs::File),
        expected_code: i32,
    ) {
        let db = migrated(label).await;
        let (master, slave, slave_path) = open_pty();
        let work = TempDir::new(label);
        let (mut child, master, transcript) =
            user_create_waiting_for_password(&db, &work, slave, master).await;

        interrupt(&child, &master);

        let status = tokio::time::timeout(Duration::from_secs(60), child.wait())
            .await
            .expect("the command finishes")
            .unwrap();
        let shown = String::from_utf8_lossy(&transcript.lock().unwrap()).to_string();
        assert_eq!(status.code(), Some(expected_code), "{label}:\n{shown}");

        // Reopening the slave reads the pty's termios back without racing the
        // child's own exit: it is a property of the pty itself, not of any
        // one file descriptor onto it.
        let reopened = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&slave_path)
            .unwrap();
        let attrs = rustix::termios::tcgetattr(&reopened).unwrap();
        assert!(
            attrs
                .local_modes
                .contains(rustix::termios::LocalModes::ECHO),
            "{label}: echo was left off after the interrupt:\n{shown}"
        );
    }

    #[tokio::test]
    async fn sigint() {
        assert_restores_terminal(
            "cli-tty-sigint",
            |child, _master| {
                let pid = child.id().expect("child has a pid") as libc::pid_t;
                assert_eq!(unsafe { libc::kill(pid, libc::SIGINT) }, 0);
            },
            130,
        )
        .await;
    }

    #[tokio::test]
    async fn sigterm() {
        assert_restores_terminal(
            "cli-tty-sigterm",
            |child, _master| {
                let pid = child.id().expect("child has a pid") as libc::pid_t;
                assert_eq!(unsafe { libc::kill(pid, libc::SIGTERM) }, 0);
            },
            143,
        )
        .await;
    }

    #[tokio::test]
    async fn sighup() {
        assert_restores_terminal(
            "cli-tty-sighup",
            |child, _master| {
                let pid = child.id().expect("child has a pid") as libc::pid_t;
                assert_eq!(unsafe { libc::kill(pid, libc::SIGHUP) }, 0);
            },
            129,
        )
        .await;
    }

    /// The interrupt character (Ctrl-C, byte `0x03`), typed at the terminal
    /// rather than sent with `kill`: the pty's line discipline (`ISIG` is on
    /// by default) turns it into `SIGINT` for the foreground process itself,
    /// so `trovato` never reads the byte.
    #[tokio::test]
    async fn interrupt_character() {
        use std::io::Write;

        assert_restores_terminal(
            "cli-tty-ctrl-c",
            |_child, master| {
                let mut writer = master.try_clone().unwrap();
                writer.write_all(&[0x03]).unwrap();
            },
            130,
        )
        .await;
    }
}

// =============================================================================
// trovato theme
// =============================================================================

/// `trovato theme set` sets each host of a comma separated list in turn, and
/// stops at the first one it refuses: that one is named, the sites before it
/// stay set and those after it are untouched.
#[tokio::test]
async fn theme_set_takes_several_hosts_and_stops_at_a_refused_one() {
    let db = migrated("cli_theme_hosts").await;
    let mut sites = Vec::new();
    for name in ["one", "two", "three"] {
        let site = Uuid::now_v7();
        sqlx::query("INSERT INTO tenant (id, name, machine_name) VALUES ($1, $2, $2)")
            .bind(site)
            .bind(name)
            .execute(db.pool())
            .await
            .unwrap();
        sqlx::query("INSERT INTO tenant_domain (hostname, tenant_id) VALUES ($1, $2)")
            .bind(format!("{name}.cli-theme.test"))
            .bind(site)
            .execute(db.pool())
            .await
            .unwrap();
        sites.push(site);
    }
    let theme_of = |site: Uuid| {
        sqlx::query_scalar::<_, serde_json::Value>(
            "SELECT value FROM site_config WHERE tenant_id = $1 AND key = 'theme_default'",
        )
        .bind(site)
        .fetch_optional(db.pool())
    };
    let work = TempDir::new("cli-theme");
    let settings = work.0.join("settings.json");
    std::fs::write(&settings, r#"{"density":"airy"}"#).unwrap();
    let settings = settings.display().to_string();
    let set = |args: Vec<&'static str>| {
        let url = db.url();
        let settings = settings.clone();
        async move {
            let themes = repo_root().join("themes").display().to_string();
            let env = [("THEMES_DIR", themes.as_str())];
            let mut all = vec!["theme", "set", "--settings", &settings];
            all.extend(args);
            run_with_env(&url, &all, "", &env).await
        }
    };

    let ran = set(vec!["one.cli-theme.test,two.cli-theme.test", "foglio"]).await;
    assert_eq!(ran.code, Some(0), "{}", ran.all());
    let foglio = Some(serde_json::json!("foglio"));
    assert_eq!(theme_of(sites[0]).await.unwrap(), foglio);
    assert_eq!(theme_of(sites[1]).await.unwrap(), foglio);
    assert_eq!(theme_of(sites[2]).await.unwrap(), None);
    for (host, site) in ["one", "two"].iter().zip(&sites) {
        let sheet: serde_json::Value = sqlx::query_scalar(
            "SELECT value FROM site_config WHERE tenant_id = $1 AND key = 'theme_css.foglio'",
        )
        .bind(site)
        .fetch_one(db.pool())
        .await
        .unwrap();
        let said = format!(
            "The site at {host}.cli-theme.test now uses foglio.\n  stylesheet /_theme/{}.css, \
             body class \"theme-",
            sheet["sha256"].as_str().unwrap()
        );
        assert!(ran.stdout.contains(&said), "{said}\n{}", ran.all());
    }

    let ran = set(vec![
        "one.cli-theme.test,nowhere.invalid,three.cli-theme.test",
        "bolina",
    ])
    .await;
    assert_ne!(ran.code, Some(0), "{}", ran.all());
    assert!(ran.stderr.contains("nowhere.invalid"), "{}", ran.all());
    assert_eq!(
        theme_of(sites[0]).await.unwrap(),
        Some(serde_json::json!("bolina"))
    );
    assert_eq!(theme_of(sites[1]).await.unwrap(), foglio);
    assert_eq!(theme_of(sites[2]).await.unwrap(), None);
}

/// `trovato theme offer` offers a theme kept for one site to that site alone,
/// beside what it was offered before; a rerun, of it or of `theme set`, writes
/// nothing; an unknown theme or site is refused with nothing stored.
#[tokio::test]
async fn theme_offer_offers_a_theme_to_one_site_and_a_rerun_changes_nothing() {
    let db = migrated("cli_theme_offer").await;
    let mut sites = Vec::new();
    for name in ["ours", "other"] {
        let site = Uuid::now_v7();
        sqlx::query("INSERT INTO tenant (id, name, machine_name) VALUES ($1, $2, $2)")
            .bind(site)
            .bind(name)
            .execute(db.pool())
            .await
            .unwrap();
        sqlx::query("INSERT INTO tenant_domain (hostname, tenant_id) VALUES ($1, $2)")
            .bind(format!("{name}.cli-offer.test"))
            .bind(site)
            .execute(db.pool())
            .await
            .unwrap();
        sites.push(site);
    }
    // Only the themes used here: each command parses every theme it is given.
    let themes = tempfile::tempdir().unwrap();
    for theme in [
        "themes/foglio",
        "themes/manuale",
        "crates/kernel/tests/fixtures/bg46c_themes/manuale_child",
    ] {
        let theme = repo_root().join(theme);
        std::os::unix::fs::symlink(&theme, themes.path().join(theme.file_name().unwrap())).unwrap();
    }
    let dirs = themes.path().to_str().unwrap();
    let theme = async |args: &[&str]| {
        let mut all = vec!["theme"];
        all.extend(args);
        run_with_env(&db.url(), &all, "", &[("THEMES_DIR", dirs)]).await
    };
    // Every row of a site's settings, its tiles and its looks, with when each
    // was written.
    let rows = async |site: Uuid| -> Vec<String> {
        sqlx::query_scalar(
            "SELECT key || value::text || updated::text FROM site_config WHERE tenant_id = $1 \
             UNION ALL SELECT p.machine_name || i.changed::text FROM tile_placement p \
             JOIN item i ON i.id = p.tile_id WHERE p.tenant_id = $1 \
             UNION ALL SELECT note || revision::text FROM site_theme_revision WHERE tenant_id = $1 \
             ORDER BY 1",
        )
        .bind(site)
        .fetch_all(db.pool())
        .await
        .unwrap()
    };
    let extra = async |site: Uuid| -> Option<serde_json::Value> {
        sqlx::query_scalar(
            "SELECT value FROM site_config WHERE tenant_id = $1 AND key = 'themes_extra'",
        )
        .bind(site)
        .fetch_optional(db.pool())
        .await
        .unwrap()
    };
    let other_before = rows(sites[1]).await;

    // Commands that do not wait on each other run together: each start of the
    // binary takes seconds.
    let refused = tokio::join!(
        // Not offered yet, so not to be chosen.
        theme(&["set", "ours.cli-offer.test", "manuale_child"]),
        theme(&["offer", "nosuch", "ours"]),
        theme(&["offer", "foglio", "nowhere"]),
    );
    for (ran, said) in [
        (refused.0, "not offered to this site"),
        (refused.1, "nosuch is not installed"),
        (refused.2, "no site named nowhere"),
    ] {
        assert_eq!(ran.code, Some(1), "{}", ran.all());
        assert!(ran.stderr.contains(said), "{}", ran.all());
    }
    assert_eq!(extra(sites[0]).await, None);

    // Two offers at once: neither drops the other's theme.
    let (foglio, child) = tokio::join!(
        theme(&["offer", "foglio", "ours"]),
        theme(&["offer", "manuale_child", "ours"]),
    );
    for (ran, said) in [
        (foglio, "foglio is now offered to ours.\n"),
        (child, "manuale_child is now offered to ours.\n"),
    ] {
        assert_eq!(ran.code, Some(0), "{}", ran.all());
        assert!(ran.stdout.contains(said), "{}", ran.all());
    }
    let offered = extra(sites[0]).await.unwrap();
    let mut names: Vec<&str> = offered
        .as_array()
        .unwrap()
        .iter()
        .map(|name| name.as_str().unwrap())
        .collect();
    names.sort_unstable();
    assert_eq!(names, ["foglio", "manuale_child"]);
    let ran = theme(&["set", "ours.cli-offer.test", "manuale_child"]).await;
    assert_eq!(ran.code, Some(0), "{}", ran.all());

    let before = rows(sites[0]).await;
    assert!(
        before.iter().any(|row| row.starts_with("docs_tree")),
        "{before:?}"
    );
    let (offer, set, other) = tokio::join!(
        theme(&["offer", "manuale_child", "ours"]),
        theme(&["set", "ours.cli-offer.test", "manuale_child"]),
        theme(&["set", "other.cli-offer.test", "manuale_child"]),
    );
    assert_eq!(offer.code, Some(0), "{}", offer.all());
    assert!(
        offer
            .stdout
            .contains("manuale_child is already offered to ours; nothing changed.\n"),
        "{}",
        offer.all()
    );
    assert_eq!(set.code, Some(0), "{}", set.all());
    assert_eq!(rows(sites[0]).await, before);

    // The other site is given nothing, and may not choose it.
    assert_eq!(other.code, Some(1), "{}", other.all());
    assert!(
        other.stderr.contains("not offered to this site"),
        "{}",
        other.all()
    );
    assert_eq!(rows(sites[1]).await, other_before);
}

// =============================================================================
// trovato mail (B341)
// =============================================================================

/// `trovato mail limits` sets, merges and clears one site's own limits in
/// the place the mail workers read them, and leaves the rest of the site's
/// data alone; an unknown site is refused.
#[tokio::test]
async fn mail_limits_set_merge_and_clear_a_sites_own_limits() {
    use trovato_kernel::services::mail_worker::{SiteMailLimits, site_mail_limits};
    let db = migrated("cli_mail_limits").await;
    let tenant = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO tenant (id, name, machine_name, data) VALUES ($1, 'Blog', 'cli_site', $2)",
    )
    .bind(tenant)
    .bind(serde_json::json!({"theme": "kept"}))
    .execute(db.pool())
    .await
    .unwrap();

    let ran = run(
        &db.url(),
        &[
            "mail", "limits", "cli_site", "--hourly", "200", "--daily", "1000",
        ],
        "",
    )
    .await;
    assert_eq!(ran.code, Some(0), "{}", ran.all());
    assert!(
        ran.stdout.contains("200 (this site's own)"),
        "{}",
        ran.all()
    );
    let want = SiteMailLimits {
        hourly: Some(200),
        daily: Some(1000),
        transactional_hourly: None,
    };
    assert_eq!(site_mail_limits(db.pool(), tenant).await.unwrap(), want);

    let ran = run(
        &db.url(),
        &["mail", "limits", "cli_site", "--transactional-hourly", "0"],
        "",
    )
    .await;
    assert_eq!(ran.code, Some(0), "{}", ran.all());
    assert_eq!(
        site_mail_limits(db.pool(), tenant).await.unwrap(),
        SiteMailLimits {
            transactional_hourly: Some(0),
            ..want
        },
        "a limit not given keeps what the site had"
    );
    let logged: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM system_log WHERE log_type = 'config' AND message = 'site mail limits saved'",
    )
    .fetch_one(db.pool())
    .await
    .unwrap();
    assert_eq!(logged, 2);

    let ran = run(&db.url(), &["mail", "limits", "cli_site", "--clear"], "").await;
    assert_eq!(ran.code, Some(0), "{}", ran.all());
    assert!(ran.stdout.contains("(network default)"), "{}", ran.all());
    let data: serde_json::Value = sqlx::query_scalar("SELECT data FROM tenant WHERE id = $1")
        .bind(tenant)
        .fetch_one(db.pool())
        .await
        .unwrap();
    assert_eq!(
        data,
        serde_json::json!({"theme": "kept"}),
        "only mail_limits went"
    );

    let ran = run(
        &db.url(),
        &["mail", "limits", "no_such_site", "--hourly", "1"],
        "",
    )
    .await;
    assert_ne!(ran.code, Some(0), "{}", ran.all());
    assert!(ran.stderr.contains("no site"), "{}", ran.all());
}

/// `trovato mail suppress` and `unsuppress` change the list the workers
/// check before every send; a malformed address is refused.
#[tokio::test]
async fn mail_suppress_and_unsuppress_change_the_suppression_list() {
    let db = migrated("cli_mail_suppress").await;
    let reason = |pool: PgPool| async move {
        sqlx::query_as::<_, (String, Option<String>)>(
            "SELECT reason, detail FROM mail_suppression WHERE address = 'someone@example.com'",
        )
        .fetch_optional(&pool)
        .await
        .unwrap()
    };

    let ran = run(
        &db.url(),
        &[
            "mail",
            "suppress",
            "Someone@Example.com",
            "--detail",
            "ticket 123",
        ],
        "",
    )
    .await;
    assert_eq!(ran.code, Some(0), "{}", ran.all());
    assert_eq!(
        reason(db.pool().clone()).await,
        Some(("manual".to_string(), Some("ticket 123".to_string()))),
        "stored lower case, as the workers compare it"
    );
    let ran = run(&db.url(), &["mail", "suppress", "someone@example.com"], "").await;
    assert_eq!(ran.code, Some(0), "{}", ran.all());
    assert!(ran.stdout.contains("already"), "{}", ran.all());

    let ran = run(&db.url(), &["mail", "suppress", "not an address"], "").await;
    assert_ne!(ran.code, Some(0), "{}", ran.all());

    let ran = run(
        &db.url(),
        &["mail", "unsuppress", "someone@example.com"],
        "",
    )
    .await;
    assert_eq!(ran.code, Some(0), "{}", ran.all());
    assert!(ran.stdout.contains("manual"), "{}", ran.all());
    assert_eq!(reason(db.pool().clone()).await, None);
    let logged: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM system_log WHERE log_type = 'config' AND message LIKE 'mail address %suppressed'",
    )
    .fetch_one(db.pool())
    .await
    .unwrap();
    assert_eq!(logged, 2, "one suppress and one unsuppress");
}

/// A complaint stops bulk mail only; `suppress` on such an address widens it
/// to all mail, and `suppressed` says why an address is on the list. A note
/// with a control character is refused. The site log keeps the address
/// masked.
#[tokio::test]
async fn mail_suppress_widens_a_complaint_and_suppressed_reads_the_list() {
    let db = migrated("cli_mail_widen").await;
    sqlx::query(
        "INSERT INTO mail_suppression (address, reason) VALUES ('fan@example.com', 'complaint')",
    )
    .execute(db.pool())
    .await
    .unwrap();

    let ran = run(&db.url(), &["mail", "suppressed", "fan@example.com"], "").await;
    assert!(ran.stdout.contains("complaint"), "{}", ran.all());
    let ran = run(&db.url(), &["mail", "suppress", "FAN@example.com"], "").await;
    assert_eq!(ran.code, Some(0), "{}", ran.all());
    assert!(ran.stdout.contains("any mail now"), "{}", ran.all());
    let ran = run(&db.url(), &["mail", "suppressed", "fan@example.com"], "").await;
    assert!(ran.stdout.contains("manual"), "{}", ran.all());
    let ran = run(&db.url(), &["mail", "suppressed", "nobody@example.com"], "").await;
    assert!(ran.stdout.contains("is not suppressed"), "{}", ran.all());

    let ran = run(
        &db.url(),
        &["mail", "suppress", "x@example.com", "--detail", "a\u{7}b"],
        "",
    )
    .await;
    assert_ne!(ran.code, Some(0), "{}", ran.all());

    let logged: Vec<String> = sqlx::query_scalar(
        "SELECT context::text FROM system_log WHERE message = 'mail address suppressed'",
    )
    .fetch_all(db.pool())
    .await
    .unwrap();
    assert_eq!(logged.len(), 1);
    assert!(logged[0].contains("F***@example.com"), "masked: {logged:?}");
}

/// Limits written by hand before B341 are read key by key, as the workers
/// read them, so a merge keeps a good key beside a bad one; with no site
/// named, `limits` lists the sites.
#[tokio::test]
async fn mail_limits_merge_keeps_a_hand_written_limit() {
    use trovato_kernel::services::mail_worker::{SiteMailLimits, site_mail_limits};
    let db = migrated("cli_mail_legacy").await;
    let tenant = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO tenant (id, name, machine_name, data) VALUES ($1, 'Old site', 'old_site', $2)",
    )
    .bind(tenant)
    .bind(serde_json::json!({"mail_limits": {"hourly": 200, "daily": "1000"}}))
    .execute(db.pool())
    .await
    .unwrap();
    let ran = run(
        &db.url(),
        &["mail", "limits", "old_site", "--transactional-hourly", "5"],
        "",
    )
    .await;
    assert_eq!(ran.code, Some(0), "{}", ran.all());
    assert_eq!(
        site_mail_limits(db.pool(), tenant).await.unwrap(),
        SiteMailLimits {
            hourly: Some(200),
            daily: None,
            transactional_hourly: Some(5)
        },
        "the enforced hourly limit survives; the unreadable daily one was never enforced"
    );
    let ran = run(&db.url(), &["mail", "limits"], "").await;
    assert_eq!(ran.code, Some(0), "{}", ran.all());
    assert!(ran.stdout.contains("old_site  (Old site)"), "{}", ran.all());
}

// =============================================================================
// trovato queue-runner (B341)
// =============================================================================

/// The resident queue runner's setting, as the kernel reads it.
async fn queue_runner_config(pool: &PgPool) -> trovato_kernel::cron::QueueRunnerConfig {
    trovato_kernel::models::SiteConfig::get(pool, "queue_runner")
        .await
        .unwrap()
        .map(|v| serde_json::from_value(v).unwrap())
        .unwrap_or_default()
}

/// `trovato queue-runner enable` and `disable` change the setting the
/// kernel reads at boot and on every cron run, with no SQL, and write the
/// change to the site log as the cron report's form does. A value out of
/// range is refused and changes nothing.
#[tokio::test]
async fn queue_runner_enable_and_disable_change_the_kernels_setting() {
    let db = migrated("cli_queue_runner").await;
    assert!(
        !queue_runner_config(db.pool()).await.enabled,
        "off by default"
    );

    let ran = run(
        &db.url(),
        &["queue-runner", "enable", "--poll-interval-secs", "2"],
        "",
    )
    .await;
    assert_eq!(ran.code, Some(0), "{}", ran.all());
    let config = queue_runner_config(db.pool()).await;
    assert!(config.enabled, "{}", ran.all());
    assert_eq!(config.poll_interval_secs, 2);
    assert!(
        ran.stdout.contains("restart"),
        "says a restart starts it: {}",
        ran.all()
    );
    let logged: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM system_log WHERE log_type = 'config' \
         AND message = 'queue runner setting saved'",
    )
    .fetch_one(db.pool())
    .await
    .unwrap();
    assert_eq!(logged, 1, "the change is in the site log");

    let ran = run(
        &db.url(),
        &["queue-runner", "enable", "--poll-interval-secs", "0"],
        "",
    )
    .await;
    assert_ne!(ran.code, Some(0), "0 is refused: {}", ran.all());
    assert!(ran.stderr.contains("1 to 3600"), "{}", ran.all());
    assert_eq!(queue_runner_config(db.pool()).await.poll_interval_secs, 2);

    let ran = run(&db.url(), &["queue-runner", "disable"], "").await;
    assert_eq!(ran.code, Some(0), "{}", ran.all());
    let config = queue_runner_config(db.pool()).await;
    assert!(!config.enabled);
    assert_eq!(config.poll_interval_secs, 2, "disable keeps the interval");

    let ran = run(&db.url(), &["queue-runner", "show"], "").await;
    assert_eq!(ran.code, Some(0), "{}", ran.all());
    assert!(ran.stdout.contains("off"), "{}", ran.all());
}

/// One cron run on `cron`, waiting out a run another test holds the shared
/// cron lock for.
async fn cron_tasks(cron: &trovato_kernel::cron::CronService) -> Vec<String> {
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        match cron.run().await {
            trovato_kernel::cron::CronResult::Completed { tasks_run, .. } => return tasks_run,
            other if Instant::now() > deadline => panic!("cron never ran: {other:?}"),
            _ => tokio::time::sleep(Duration::from_millis(200)).await,
        }
    }
}

/// B341: with the setting on, cron hands draining over only once a runner is
/// running in its own process. Switched on and not yet started, which is
/// every server between the save and its restart, cron keeps draining.
#[tokio::test]
async fn cron_drains_until_its_own_runner_is_running() {
    use std::sync::Arc;
    use trovato_kernel::cron::{CronService, QUEUE_DRAIN_LEFT_TO_RUNNER, QueueRunnerConfig};

    let db = migrated("cron_runner_handoff").await;
    let cron = Arc::new(CronService::new(
        redis::Client::open(trovato_test_utils::env::redis_url()).unwrap(),
        db.pool().clone(),
    ));
    trovato_kernel::cron::save_queue_runner_config(
        db.pool(),
        &QueueRunnerConfig {
            enabled: true,
            poll_interval_secs: 1,
        },
    )
    .await
    .unwrap();

    let tasks = cron_tasks(&cron).await;
    assert!(
        !tasks.iter().any(|t| t == QUEUE_DRAIN_LEFT_TO_RUNNER),
        "switched on but no runner started: cron must still drain: {tasks:?}"
    );

    let token = tokio_util::sync::CancellationToken::new();
    let runner = tokio::spawn(cron.clone().run_queue_runner(token.clone()));
    let started = Instant::now();
    while !cron.queue_runner_running() {
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "the runner never started"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let tasks = cron_tasks(&cron).await;
    assert!(
        tasks.iter().any(|t| t == QUEUE_DRAIN_LEFT_TO_RUNNER),
        "with this process's runner running, cron leaves draining to it: {tasks:?}"
    );

    token.cancel();
    runner.await.unwrap();
    assert!(
        !cron.queue_runner_running(),
        "a stopped runner hands draining back"
    );
    let tasks = cron_tasks(&cron).await;
    assert!(
        !tasks.iter().any(|t| t == QUEUE_DRAIN_LEFT_TO_RUNNER),
        "{tasks:?}"
    );
}

/// A cycle stored before B341 outside today's range (0 was taken, and ran as
/// 1) still loads, so `disable` is not refused for it.
#[tokio::test]
async fn queue_runner_disable_works_with_a_legacy_cycle() {
    let db = migrated("cli_queue_runner_legacy").await;
    trovato_kernel::models::SiteConfig::set(
        db.pool(),
        "queue_runner",
        serde_json::json!({"enabled": true, "poll_interval_secs": 0}),
    )
    .await
    .unwrap();
    let ran = run(&db.url(), &["queue-runner", "disable"], "").await;
    assert_eq!(ran.code, Some(0), "{}", ran.all());
    let config = queue_runner_config(db.pool()).await;
    assert!(!config.enabled);
    assert_eq!(
        config.poll_interval_secs, 1,
        "read as the nearest allowed cycle"
    );
}

// =============================================================================
// trovato import: inside the running server (B458)
// =============================================================================

fn import_item_line(id: Uuid, title: &str) -> String {
    format!(
        "{}\n",
        serde_json::json!({
            "type": "item", "id": id, "item_type": "page", "title": title,
            "author_id": Uuid::nil(), "created": 1_388_534_400, "changed": 1_451_606_400
        })
    )
}

async fn item_title(pool: &PgPool, id: Uuid) -> Option<String> {
    sqlx::query_scalar("SELECT title FROM item WHERE id = $1")
        .bind(id)
        .fetch_optional(pool)
        .await
        .unwrap()
}

/// With no server, `trovato import` imports in its own process and says so;
/// with one serving the site, it hands the file to that server, waits, and
/// prints the same result, exiting nonzero when a line fails.
#[tokio::test]
async fn import_runs_inside_a_running_server_and_in_process_without_one() {
    let _redis = IsolatedRedis::claim();
    let db = migrated("cli_import_server").await;
    sqlx::query(
        "INSERT INTO site_config (tenant_id, key, value) \
         VALUES ($1, 'installed', 'true'::jsonb) \
         ON CONFLICT (tenant_id, key) DO UPDATE SET value = EXCLUDED.value",
    )
    .bind(trovato_kernel::models::tenant::DEFAULT_TENANT_ID)
    .execute(db.pool())
    .await
    .unwrap();

    // No server: in this process, as before.
    let alone = Uuid::now_v7();
    let ran = run(
        &db.url(),
        &["import", "-"],
        &import_item_line(alone, "B458 alone"),
    )
    .await;
    assert_eq!(ran.code, Some(0), "{}", ran.all());
    assert!(
        ran.stdout
            .contains("No server is running for this site; importing in this process."),
        "{}",
        ran.all()
    );
    assert!(
        ran.stdout.contains("Imported 1 records from -:"),
        "{}",
        ran.all()
    );
    assert_eq!(
        item_title(db.pool(), alone).await.as_deref(),
        Some("B458 alone")
    );

    let server = Server::start(&db.url()).await;
    let deadline = Instant::now() + Duration::from_secs(60);
    while !trovato_kernel::import::job::server_present(db.pool())
        .await
        .unwrap()
    {
        assert!(
            Instant::now() < deadline,
            "the server never said it was there"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    // The command and the server share the site's file storage.
    let uploads = server._work.0.join("uploads");
    let uploads = uploads.to_str().unwrap();
    let env = [("UPLOADS_DIR", uploads)];

    let served = Uuid::now_v7();
    let ran = run_with_env(
        &db.url(),
        &["import", "-"],
        &import_item_line(served, "B458 served"),
        &env,
    )
    .await;
    assert_eq!(ran.code, Some(0), "{}", ran.all());
    assert!(
        ran.stdout
            .contains("Handed to the running server as import job"),
        "{}",
        ran.all()
    );
    assert!(
        ran.stdout.contains("Imported 1 records from -:"),
        "{}",
        ran.all()
    );
    assert!(
        ran.stdout
            .contains("  item: 1 created, 0 updated, 0 unchanged, 0 deleted"),
        "{}",
        ran.all()
    );
    assert_eq!(
        item_title(db.pool(), served).await.as_deref(),
        Some("B458 served")
    );

    // A failing line: nonzero, the line named, nothing written.
    let rolled_back = Uuid::now_v7();
    let bad = format!(
        "{}{}\n",
        import_item_line(rolled_back, "B458 rolled back"),
        serde_json::json!({"type": "no_such_record_type", "id": Uuid::now_v7()})
    );
    let ran = run_with_env(&db.url(), &["import", "-"], &bad, &env).await;
    assert_ne!(ran.code, Some(0), "{}", ran.all());
    assert!(ran.stderr.contains("line 2:"), "{}", ran.all());
    assert!(
        ran.stderr.contains("(nothing was imported)"),
        "{}",
        ran.all()
    );
    assert_eq!(item_title(db.pool(), rolled_back).await, None);

    // A dry run: reported, nothing written.
    let dry = Uuid::now_v7();
    let ran = run_with_env(
        &db.url(),
        &["import", "-", "--dry-run"],
        &import_item_line(dry, "B458 dry"),
        &env,
    )
    .await;
    assert_eq!(ran.code, Some(0), "{}", ran.all());
    assert!(
        ran.stdout.contains("Would import 1 records from -:"),
        "{}",
        ran.all()
    );
    assert!(
        ran.stdout.contains("1 change(s), none written."),
        "{}",
        ran.all()
    );
    assert_eq!(item_title(db.pool(), dry).await, None);

    // `--in-process` runs here even with the server there.
    let forced = Uuid::now_v7();
    let ran = run(
        &db.url(),
        &["import", "-", "--in-process"],
        &import_item_line(forced, "B458 forced"),
    )
    .await;
    assert_eq!(ran.code, Some(0), "{}", ran.all());
    assert!(!ran.stdout.contains("Handed to"), "{}", ran.all());
    assert!(
        !ran.stdout.contains("No server is running"),
        "{}",
        ran.all()
    );
    assert_eq!(
        item_title(db.pool(), forced).await.as_deref(),
        Some("B458 forced")
    );

    // No upload is left behind.
    let left: Vec<_> = std::fs::read_dir(uploads)
        .map(|dir| {
            dir.filter_map(Result::ok)
                .map(|e| e.file_name().to_string_lossy().to_string())
                .filter(|name| name.starts_with(".trovato-import-"))
                .collect()
        })
        .unwrap_or_default();
    assert!(left.is_empty(), "uploads left behind: {left:?}");

    server.stop().await;
}

// =============================================================================
// B413: a first administrator with no email address
// =============================================================================

/// The full server state, in this process, against `db`: what the installer
/// routes and `trovato install` both hand to `create_admin`. No plugins.
async fn state_for(db: &ScratchDb, plugins: &TempDir) -> trovato_kernel::state::AppState {
    trovato_test_utils::env::load_dotenv();
    let mut config = trovato_kernel::config::Config::from_env().expect("load the config");
    config.database_url = db.url();
    config.redis_url = redis_url();
    config.plugins_dirs = vec![plugins.0.clone()];
    config.templates_dirs = vec![repo_root().join("templates")];
    trovato_kernel::state::AppState::new(&config)
        .await
        .expect("start the server state")
}

/// **Red before B413: `create_admin` refused an empty address with "Valid
/// email is required".** An empty address creates the administrator with
/// `mail = ''`, as the admin "Add user" form and `trovato user create` already
/// do; a malformed one is still refused and creates nothing.
#[tokio::test]
async fn create_admin_allows_an_empty_address_and_refuses_a_malformed_one() {
    use trovato_kernel::services::install::{CreateAdminError, create_admin};
    let db = migrated("b413_create_admin").await;
    let plugins = TempDir::new("b413-create-admin-plugins");
    let state = state_for(&db, &plugins).await;

    let refused = create_admin(
        &state,
        "b413_malformed",
        "not-an-address",
        INSTALL_PASSWORD.to_string(),
        "installer",
    )
    .await;
    assert!(
        matches!(refused, Err(CreateAdminError::Email(_))),
        "a malformed address is refused as an email problem"
    );
    assert_eq!(admin_count(db.pool()).await, 0, "nothing was created");
    assert!(account(db.pool(), "b413_malformed").await.is_none());

    let created = create_admin(
        &state,
        "b413_no_mail",
        "",
        INSTALL_PASSWORD.to_string(),
        "installer",
    )
    .await;
    let user = match created {
        Ok(user) => user,
        Err(CreateAdminError::Email(msg)) => panic!("an empty address was refused: {msg}"),
        Err(_) => panic!("create_admin failed for an empty address"),
    };
    assert_eq!(user.mail, "");
    let stored = account(db.pool(), "b413_no_mail")
        .await
        .expect("the administrator exists");
    assert_eq!(stored.mail.as_deref(), Some(""), "stored with no address");
    assert!(stored.is_admin);
    assert_eq!(admin_count(db.pool()).await, 1);
    assert!(password_verifies(db.pool(), "b413_no_mail", INSTALL_PASSWORD).await);
}

/// The element of `page` whose `id` is `id`, from its `<` to its `>`.
fn element_with_id<'a>(page: &'a str, id: &str) -> &'a str {
    let marker = format!(r#"id="{id}""#);
    let at = page
        .find(&marker)
        .unwrap_or_else(|| panic!("no element {id} on the page:\n{page}"));
    let start = page[..at].rfind('<').unwrap();
    let end = at + page[at..].find('>').unwrap();
    &page[start..=end]
}

/// **Red before B413: the installer's admin step refused an empty email
/// field.** The field is optional and says what an account without an address
/// gives up; an empty one creates the administrator with no address and the
/// next step, the site step, loads for the same browser. A malformed address
/// is still refused, the message on the email field.
#[tokio::test]
async fn installer_admin_step_accepts_an_empty_email() {
    // A Redis of its own: the installer forms are rate limited per client.
    let _redis = IsolatedRedis::claim();
    let db = migrated("b413_installer_no_mail").await;
    let server = Server::start(&db.url()).await;

    let (hidden, cookies) = server.form("/install/admin", "").await;
    let (_, page) = server.get("/install/admin").await.unwrap();
    let email = element_with_id(&page, "email");
    assert!(
        !email.contains("required"),
        "the email field is optional: {email}"
    );
    assert!(
        page.contains("Without an address this account cannot reset its password by email."),
        "the field says what an empty address means:\n{page}"
    );

    // Malformed: refused, on the email field, nothing written.
    let (status, page) = server
        .submit_page(
            "/install/admin",
            &cookies,
            &hidden,
            &[
                ("username", "b413_installer"),
                ("email", "not-an-address"),
                ("password", PASSWORD),
                ("password_confirm", PASSWORD),
            ],
        )
        .await;
    assert_eq!(status, 200, "the form is shown again with its error");
    assert!(
        element_with_id(&page, "email").contains(r#"aria-invalid="true""#),
        "the email field is marked invalid:\n{page}"
    );
    assert!(
        page.contains("Enter a valid email address, or leave it empty."),
        "{page}"
    );
    assert!(account(db.pool(), "b413_installer").await.is_none());

    // Empty: accepted.
    let (hidden, cookies) = server.form("/install/admin", &cookies).await;
    let (status, page) = server
        .submit_page(
            "/install/admin",
            &cookies,
            &hidden,
            &[
                ("username", "b413_installer"),
                ("email", ""),
                ("password", PASSWORD),
                ("password_confirm", PASSWORD),
            ],
        )
        .await;
    assert_eq!(status, 303, "an empty email is accepted:\n{page}");
    let admin = account(db.pool(), "b413_installer")
        .await
        .expect("the administrator exists");
    assert_eq!(admin.mail.as_deref(), Some(""));
    assert!(admin.is_admin);

    // The next step loads for this browser, with no sign in asked.
    let site = http()
        .get(format!("{}/install/site", server.base))
        .header("cookie", &cookies)
        .send()
        .await
        .unwrap();
    assert_eq!(site.status().as_u16(), 200);
    let site = site.text().await.unwrap();
    assert!(site.contains(r#"name="site_name""#), "{site}");
    assert!(
        !site.contains(r#"name="admin_name""#),
        "the administrator's own session is not asked to sign in:\n{site}"
    );

    server.stop().await;
}

/// **Red before B413: `trovato install` with no `--admin-mail` (and no
/// TROVATO_INSTALL_ADMIN_MAIL) exited 1, saying the address was required.**
/// It installs the site with an administrator who has no address, and says
/// so on one line.
#[tokio::test]
async fn install_without_an_admin_mail_creates_an_administrator_with_none() {
    let _redis = IsolatedRedis::claim();
    let db = migrated("b413_install_no_mail").await;

    let ran = run(
        &db.url(),
        &[
            "install",
            "--admin-user",
            "b413_cli_admin",
            "--admin-password-stdin",
            "--site-name",
            "No Mail Site",
        ],
        &format!("{INSTALL_PASSWORD}\n"),
    )
    .await;
    assert_eq!(ran.code, Some(0), "{}", ran.all());
    assert!(installed(db.pool()).await, "the site is marked installed");
    let admin = account(db.pool(), "b413_cli_admin")
        .await
        .expect("the administrator exists");
    assert_eq!(admin.mail.as_deref(), Some(""));
    assert!(admin.is_admin);
    assert!(
        holds_role_named(db.pool(), admin.id, "administrator").await,
        "`trovato install` gives the account the administrator role"
    );
    assert!(password_verifies(db.pool(), "b413_cli_admin", INSTALL_PASSWORD).await);
    assert_eq!(
        ran.stdout
            .lines()
            .filter(|line| line.contains("no email address"))
            .count(),
        1,
        "one line says the administrator has no address:\n{}",
        ran.all()
    );
    assert!(
        ran.stdout.contains("no password reset by email"),
        "{}",
        ran.all()
    );
}

/// A malformed `--admin-mail` exits nonzero and creates nothing: no account,
/// and the site is not installed.
#[tokio::test]
async fn install_with_a_malformed_admin_mail_creates_nothing() {
    let _redis = IsolatedRedis::claim();
    let db = migrated("b413_install_bad_mail").await;

    let ran = run(
        &db.url(),
        &[
            "install",
            "--admin-user",
            "b413_cli_bad",
            "--admin-mail",
            "not-an-address",
            "--admin-password-stdin",
            "--site-name",
            "Bad Mail Site",
        ],
        &format!("{INSTALL_PASSWORD}\n"),
    )
    .await;
    assert_ne!(ran.code, Some(0), "{}", ran.all());
    assert!(!installed(db.pool()).await);
    assert_eq!(admin_count(db.pool()).await, 0);
    assert!(account(db.pool(), "b413_cli_bad").await.is_none());
}

/// The hidden `_token` and `_form_build_id` of the form `form_id` on `page`.
fn hidden_fields_of(page: &str, form_id: &str) -> Vec<(String, String)> {
    let start = page
        .find(&format!(r#"<form id="{form_id}""#))
        .unwrap_or_else(|| panic!("no form {form_id} on the page:\n{page}"));
    let form = &page[start..start + page[start..].find("</form>").unwrap()];
    ["_token", "_form_build_id"]
        .into_iter()
        .filter_map(|name| {
            let marker = format!(r#"name="{name}" value=""#);
            let value = form
                .find(&marker)
                .map(|at| &form[at + marker.len()..])
                .and_then(|rest| rest.split('"').next())?;
            Some((name.to_string(), value.to_string()))
        })
        .collect()
}

/// Sign in as `name` through the JSON login, returning the session cookie.
async fn sign_in(server: &Server, name: &str, password: &str) -> String {
    let answer = http()
        .post(format!("{}/user/login/json", server.base))
        .json(&serde_json::json!({ "username": name, "password": password }))
        .send()
        .await
        .unwrap();
    let cookies: Vec<String> = answer
        .headers()
        .get_all("set-cookie")
        .iter()
        .filter_map(|v| v.to_str().ok())
        .filter_map(|v| v.split(';').next())
        .map(str::to_string)
        .collect();
    let status = answer.status();
    assert!(
        status.is_success(),
        "sign in as {name}: {status} {}",
        answer.text().await.unwrap_or_default()
    );
    cookies.join("; ")
}

/// Save `user_id` through the admin edit form with its email field empty.
async fn edit_with_no_mail(server: &Server, cookies: &str, user_id: Uuid, fields: &[(&str, &str)]) {
    let path = format!("/admin/people/{user_id}/edit");
    let page = http()
        .get(format!("{}{path}", server.base))
        .header("cookie", cookies)
        .send()
        .await
        .unwrap();
    assert_eq!(page.status().as_u16(), 200, "GET {path}");
    let page = page.text().await.unwrap();
    let hidden = hidden_fields_of(&page, "user_form");
    let (status, answer) = server.submit_page(&path, cookies, &hidden, fields).await;
    assert_eq!(status, 303, "the edit is saved:\n{answer}");
}

/// Two accounts with no address coexist, the administrator `trovato install`
/// made and one `trovato user create` made, and saving either through the
/// admin edit form keeps its address empty.
#[tokio::test]
async fn an_installer_admin_and_a_cli_account_with_no_mail_coexist_and_stay_empty_on_edit() {
    let _redis = IsolatedRedis::claim();
    let db = migrated("b413_two_no_mail").await;

    let ran = run(
        &db.url(),
        &[
            "install",
            "--admin-user",
            "b413_first",
            "--admin-password-stdin",
            "--site-name",
            "Two Accounts",
        ],
        &format!("{INSTALL_PASSWORD}\n"),
    )
    .await;
    assert_eq!(ran.code, Some(0), "{}", ran.all());
    let ran = run(
        &db.url(),
        &["user", "create", "b413_second"],
        &format!("{PASSWORD}\n"),
    )
    .await;
    assert_eq!(ran.code, Some(0), "{}", ran.all());

    let first = account(db.pool(), "b413_first")
        .await
        .expect("installed admin");
    let second = account(db.pool(), "b413_second")
        .await
        .expect("cli account");
    assert_eq!(first.mail.as_deref(), Some(""));
    assert_eq!(second.mail.as_deref(), Some(""));

    let server = Server::start(&db.url()).await;
    let cookies = sign_in(&server, "b413_first", INSTALL_PASSWORD).await;
    edit_with_no_mail(
        &server,
        &cookies,
        second.id,
        &[("name", "b413_second"), ("mail", ""), ("status", "1")],
    )
    .await;
    // The form's role boxes: a box left out unticks the role, so the
    // administrator role is ticked to keep it.
    let administrator: Uuid = sqlx::query_scalar("SELECT id FROM roles WHERE is_admin")
        .fetch_one(db.pool())
        .await
        .unwrap();
    let administrator_box = format!("role_{administrator}");
    edit_with_no_mail(
        &server,
        &cookies,
        first.id,
        &[
            ("name", "b413_first"),
            ("mail", ""),
            ("status", "1"),
            (administrator_box.as_str(), "1"),
        ],
    )
    .await;
    server.stop().await;

    let first = account(db.pool(), "b413_first").await.unwrap();
    let second = account(db.pool(), "b413_second").await.unwrap();
    assert_eq!(
        first.mail.as_deref(),
        Some(""),
        "the admin's address stays empty"
    );
    assert_eq!(
        second.mail.as_deref(),
        Some(""),
        "the account's address stays empty"
    );
    assert!(first.is_admin, "the administrator is still one");
}

// =============================================================================
// B413: trovato item delete
// =============================================================================

/// The in tree plugin `name`, copied into `work`'s plugins directory (its
/// manifest and the module `scripts/ci-build-plugins.sh` put beside it) and
/// stored as enabled in `pool`.
async fn with_plugin(pool: &PgPool, work: &TempDir, name: &str) {
    let source = repo_root().join("plugins").join(name);
    let wasm = source.join(format!("{name}.wasm"));
    assert!(
        wasm.exists(),
        "build the fixture first: cargo build -p {name} --target wasm32-wasip1 --release \
         && cp target/wasm32-wasip1/release/{name}.wasm plugins/{name}/"
    );
    let dir = work.0.join("plugins").join(name);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::copy(&wasm, dir.join(format!("{name}.wasm"))).unwrap();
    let info = format!("{name}.info.toml");
    std::fs::copy(source.join(&info), dir.join(&info)).unwrap();
    trovato_kernel::plugin::status::install_plugin(pool, name, env!("CARGO_PKG_VERSION"))
        .await
        .unwrap();
    trovato_kernel::plugin::status::set_status(
        pool,
        name,
        trovato_kernel::plugin::status::STATUS_ENABLED,
    )
    .await
    .unwrap();
}

/// The witness plugin that logs every item write tap to `tiw_log`
/// (`plugins/test_item_writer`), enabled for `work`, with its log table
/// created.
async fn with_tap_witness(pool: &PgPool, work: &TempDir) {
    with_plugin(pool, work, "test_item_writer").await;
    sqlx::query(
        "CREATE TABLE tiw_log (id BIGSERIAL PRIMARY KEY, tap TEXT NOT NULL, \
         item_id TEXT NOT NULL, title TEXT NOT NULL, note TEXT NOT NULL)",
    )
    .execute(pool)
    .await
    .unwrap();
}

/// [`run`], in `work` (whose plugins directory the command loads).
async fn run_in(database_url: &str, work: &TempDir, args: &[&str]) -> Ran {
    let out = command(database_url, work)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .await
        .expect("run trovato");
    Ran {
        code: out.status.code(),
        stdout: String::from_utf8_lossy(&out.stdout).to_string(),
        stderr: String::from_utf8_lossy(&out.stderr).to_string(),
    }
}

/// A page with a second revision, a comment and a URL alias, as the admin
/// would leave one: everything `trovato item delete` must take with it.
async fn seed_page_with_everything(pool: &PgPool, title: &str) -> Uuid {
    let id = seed_page(pool, title).await;
    let now = chrono::Utc::now().timestamp();
    let revision = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO item_revision (id, item_id, title, author_id, status, created, fields, log) \
         VALUES ($1, $2, $3, '00000000-0000-0000-0000-000000000000', 1, $4, '{}'::jsonb, 'second')",
    )
    .bind(revision)
    .bind(id)
    .bind(title)
    .bind(now + 1)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query("UPDATE item SET current_revision_id = $2 WHERE id = $1")
        .bind(id)
        .bind(revision)
        .execute(pool)
        .await
        .unwrap();
    common::comments::Seed {
        format: "filtered_html",
        created: now,
        ..common::comments::Seed::new(id, Uuid::nil(), "a comment")
    }
    .store(pool)
    .await;
    sqlx::query("INSERT INTO url_alias (source, alias, created) VALUES ($1, $2, $3)")
        .bind(format!("/item/{id}"))
        .bind(format!("/b413-{}", id.simple()))
        .bind(now)
        .execute(pool)
        .await
        .unwrap();
    id
}

/// Rows anything still holds for item `id`, by table.
async fn rows_for_item(pool: &PgPool, id: Uuid) -> Vec<(&'static str, i64)> {
    let mut rows = Vec::new();
    for (table, sql) in [
        ("item", "SELECT count(*) FROM item WHERE id = $1"),
        (
            "item_revision",
            "SELECT count(*) FROM item_revision WHERE item_id = $1",
        ),
        ("comment", "SELECT count(*) FROM comment WHERE item_id = $1"),
    ] {
        let n: i64 = sqlx::query_scalar(sql)
            .bind(id)
            .fetch_one(pool)
            .await
            .unwrap();
        rows.push((table, n));
    }
    let aliases: i64 = sqlx::query_scalar("SELECT count(*) FROM url_alias WHERE source = $1")
        .bind(format!("/item/{id}"))
        .fetch_one(pool)
        .await
        .unwrap();
    rows.push(("url_alias", aliases));
    rows
}

/// **Red before B413: there was no `trovato item delete`.** It removes the
/// item, its revisions, comments and URL aliases, queues the removal of its
/// search index entry, fires `tap_item_delete` (the tap the admin delete
/// button fires, seen by a witness plugin), writes a site log entry, and
/// exits 0.
#[tokio::test]
async fn item_delete_removes_the_item_and_what_hangs_off_it() {
    let _redis = IsolatedRedis::claim();
    let db = migrated("b413_item_delete").await;
    let work = TempDir::new("b413-item-delete");
    with_tap_witness(db.pool(), &work).await;
    let id = seed_page_with_everything(db.pool(), "B413 doomed").await;
    let kept = seed_page_with_everything(db.pool(), "B413 kept").await;
    assert!(
        rows_for_item(db.pool(), id)
            .await
            .iter()
            .all(|(_, n)| *n > 0),
        "the fixture has something in every table"
    );
    sqlx::query("DELETE FROM search_index_queue")
        .execute(db.pool())
        .await
        .unwrap();

    let ran = run_in(&db.url(), &work, &["item", "delete", &id.to_string()]).await;
    assert_eq!(ran.code, Some(0), "{}", ran.all());
    assert!(
        ran.stdout.contains(&format!("Item '{id}' deleted.")),
        "{}",
        ran.all()
    );
    // Running servers were told before the command exited: the generation
    // bump was sent and answered, not left to a task the exit drops.
    assert!(
        ran.stdout
            .contains("Running servers have dropped their cached copies"),
        "{}",
        ran.all()
    );

    assert_eq!(
        rows_for_item(db.pool(), id).await,
        vec![
            ("item", 0),
            ("item_revision", 0),
            ("comment", 0),
            ("url_alias", 0)
        ],
        "nothing is left of the item"
    );
    assert!(
        rows_for_item(db.pool(), kept)
            .await
            .iter()
            .all(|(_, n)| *n > 0),
        "another item is untouched"
    );

    // Its search index entry: queued for the index drain, which removes the
    // page of an item that no longer exists whichever op the last trigger
    // wrote (the cascaded comment and alias deletes queue an upsert after
    // the item's own delete). Drained before the command, so this row is the
    // command's.
    let op: Option<i16> =
        sqlx::query_scalar("SELECT op FROM search_index_queue WHERE item_id = $1")
            .bind(id)
            .fetch_optional(db.pool())
            .await
            .unwrap();
    assert!(op.is_some(), "the search index entry's removal is queued");

    // The tap the admin delete button fires.
    let taps: Vec<String> = sqlx::query_scalar("SELECT tap FROM tiw_log WHERE item_id = $1")
        .bind(id.to_string())
        .fetch_all(db.pool())
        .await
        .unwrap();
    assert_eq!(
        taps,
        vec!["delete".to_string()],
        "tap_item_delete fired once"
    );

    // The site log.
    let logged: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM system_log WHERE log_type = 'content' \
         AND message = 'item deleted from the CLI' AND context->>'item_id' = $1",
    )
    .bind(id.to_string())
    .fetch_one(db.pool())
    .await
    .unwrap();
    assert_eq!(logged, 1, "one site log entry names the item");
}

/// An unknown id exits nonzero and changes nothing; several ids in one call
/// are each deleted and each reported; a call naming one unknown id among
/// known ones deletes the known ones, reports each, and exits nonzero.
#[tokio::test]
async fn item_delete_reports_each_id_and_fails_on_an_unknown_one() {
    let _redis = IsolatedRedis::claim();
    let db = migrated("b413_item_delete_many").await;
    let work = TempDir::new("b413-item-delete-many");
    let items: i64 = sqlx::query_scalar("SELECT count(*) FROM item WHERE kind <> 6")
        .fetch_one(db.pool())
        .await
        .unwrap();
    assert_eq!(
        items, 0,
        "a fresh scratch database has the tiles of its menus alone"
    );
    let a = seed_page(db.pool(), "B413 a").await;
    let b = seed_page(db.pool(), "B413 b").await;
    let c = seed_page(db.pool(), "B413 c").await;
    let unknown = Uuid::now_v7();
    let count = || async {
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM item WHERE kind <> 6")
            .fetch_one(db.pool())
            .await
            .unwrap()
    };

    let ran = run_in(&db.url(), &work, &["item", "delete", &unknown.to_string()]).await;
    assert_ne!(ran.code, Some(0), "{}", ran.all());
    assert!(
        ran.all().contains(&format!("Item '{unknown}' not found.")),
        "{}",
        ran.all()
    );
    assert_eq!(count().await, 3, "nothing changed");

    let ran = run_in(
        &db.url(),
        &work,
        &["item", "delete", &a.to_string(), &b.to_string()],
    )
    .await;
    assert_eq!(ran.code, Some(0), "{}", ran.all());
    for id in [a, b] {
        assert!(
            ran.stdout.contains(&format!("Item '{id}' deleted.")),
            "{}",
            ran.all()
        );
        assert_eq!(rows_for_item(db.pool(), id).await[0], ("item", 0));
    }
    assert_eq!(count().await, 1);

    let ran = run_in(
        &db.url(),
        &work,
        &["item", "delete", &unknown.to_string(), &c.to_string()],
    )
    .await;
    assert_ne!(ran.code, Some(0), "one id failed: {}", ran.all());
    assert!(
        ran.all().contains(&format!("Item '{unknown}' not found.")),
        "{}",
        ran.all()
    );
    assert!(
        ran.stdout.contains(&format!("Item '{c}' deleted.")),
        "an id after a failed one is still deleted: {}",
        ran.all()
    );
    assert_eq!(count().await, 0);
}

/// A site other than the default, for the hosted tests below.
async fn second_site(pool: &PgPool) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query("INSERT INTO tenant (id, name, machine_name) VALUES ($1, 'B413 site', $2)")
        .bind(id)
        .bind(format!("b413_{}", id.simple()))
        .execute(pool)
        .await
        .unwrap();
    id
}

/// A menu link at `path` in `tenant`'s main menu.
async fn menu_link_at(pool: &PgPool, tenant: Uuid, path: &str) -> Uuid {
    let id = Uuid::now_v7();
    let now = chrono::Utc::now().timestamp();
    common::menu_links::put(
        pool,
        &[common::menu_links::Link {
            id,
            created: now,
            changed: now,
            ..common::menu_links::Link::new(tenant, "main", path, "B413 link")
        }],
    )
    .await;
    id
}

/// Deleting one site's item takes that site's menu link to the item's alias
/// with it, and leaves another site's link at the same path: the delete runs
/// in the scope of the item's own site, as a request on that site would.
#[tokio::test]
async fn item_delete_leaves_another_sites_menu_link_at_the_same_path() {
    let _redis = IsolatedRedis::claim();
    let db = migrated("b413_item_delete_sites").await;
    let work = TempDir::new("b413-item-delete-sites");
    let other = second_site(db.pool()).await;
    let id = seed_page_with_everything(db.pool(), "B413 site item").await;
    let path = format!("/b413-{}", id.simple());
    let own = menu_link_at(
        db.pool(),
        trovato_kernel::models::tenant::DEFAULT_TENANT_ID,
        &path,
    )
    .await;
    let others = menu_link_at(db.pool(), other, &path).await;

    let ran = run_in(&db.url(), &work, &["item", "delete", &id.to_string()]).await;
    assert_eq!(ran.code, Some(0), "{}", ran.all());

    let left: Vec<Uuid> = sqlx::query_scalar(common::menu_links::sql(
        "SELECT id FROM {links} l WHERE path = $1",
    ))
    .bind(&path)
    .fetch_all(db.pool())
    .await
    .unwrap();
    assert!(
        !left.contains(&own),
        "the item's own site's link went with it"
    );
    assert_eq!(left, vec![others], "the other site's link is untouched");
}

/// The edge cache purge a delete records is handed to the enabled purge
/// plugin before the command exits (the HTTP purge plugin queues it), not
/// left in a pending set that dies with the process.
#[tokio::test]
async fn item_delete_hands_the_edge_cache_purge_to_a_purge_plugin() {
    let _redis = IsolatedRedis::claim();
    let db = migrated("b413_item_delete_purge").await;
    let work = TempDir::new("b413-item-delete-purge");
    with_plugin(db.pool(), &work, "trovato_cdn_purge_http").await;
    let id = seed_page(db.pool(), "B413 purged").await;

    let ran = run_in(&db.url(), &work, &["item", "delete", &id.to_string()]).await;
    assert_eq!(ran.code, Some(0), "{}", ran.all());

    let queued: Vec<String> = sqlx::query_scalar(
        "SELECT payload::text FROM plugin_queue WHERE plugin_name = 'trovato_cdn_purge_http'",
    )
    .fetch_all(db.pool())
    .await
    .unwrap();
    assert!(
        queued
            .iter()
            .any(|payload| payload.contains(&format!("item:{id}"))),
        "the item's tag reached the purge plugin: {queued:?}\n{}",
        ran.all()
    );
}

// =============================================================================
// trovato domain check (B391)
// =============================================================================

async fn seed_account(pool: &PgPool, name: &str, pass: &str, passkey_rp_id: Option<&str>) {
    let id = Uuid::now_v7();
    sqlx::query("INSERT INTO users (id, name, pass, mail, status) VALUES ($1, $2, $3, $4, 1)")
        .bind(id)
        .bind(name)
        .bind(pass)
        .bind(format!("{name}@example.com"))
        .execute(pool)
        .await
        .unwrap();
    if let Some(rp_id) = passkey_rp_id {
        sqlx::query(
            "INSERT INTO webauthn_credentials (user_id, credential_id, passkey_json, rp_id)
             VALUES ($1, $2, '{}'::jsonb, $3)",
        )
        .bind(id)
        .bind(format!("cred-{}", Uuid::now_v7()))
        .bind(rp_id)
        .execute(pool)
        .await
        .unwrap();
    }
}

#[tokio::test]
async fn domain_check_names_the_passwordless_accounts_a_move_would_lock_out() {
    let db = migrated("cli_domain_check").await;
    // The CLI's current config is SITE_URL http://localhost:3000, RP ID localhost.
    seed_account(db.pool(), "dc_alice", "", Some("")).await; // not yet backfilled
    seed_account(db.pool(), "dc_bob", "", Some("localhost")).await;
    seed_account(
        db.pool(),
        "dc_carol",
        "$argon2-placeholder",
        Some("localhost"),
    )
    .await;
    seed_account(db.pool(), "dc_dave", "", Some("new.example.test")).await;

    // A new RP ID: every localhost passkey stops working; dave's is the only one
    // that keeps working.
    let ran = run(
        &db.url(),
        &["domain", "check", "--site-url", "https://new.example.test"],
        "",
    )
    .await;
    assert_eq!(ran.code, Some(1), "{}", ran.all());
    assert!(
        ran.stdout.contains("3 of 4 passkeys would stop working"),
        "{}",
        ran.all()
    );
    assert!(ran.stdout.contains("dc_alice"), "{}", ran.all());
    assert!(ran.stdout.contains("dc_bob"), "{}", ran.all());
    assert!(
        !ran.stdout.contains("dc_carol"),
        "carol has a password: {}",
        ran.all()
    );
    assert!(
        !ran.stdout.contains("dc_dave"),
        "dave's passkey keeps working: {}",
        ran.all()
    );

    // It changed nothing.
    let rp: String = sqlx::query_scalar(
        "SELECT c.rp_id FROM webauthn_credentials c JOIN users u ON u.id = c.user_id
         WHERE u.name = 'dc_alice'",
    )
    .fetch_one(db.pool())
    .await
    .unwrap();
    assert_eq!(rp, "", "a read only check never backfills");

    // Keeping the old RP ID with the new origin related: the localhost passkeys
    // keep working. Only dave's, for another id, would stop; remove him.
    sqlx::query("DELETE FROM users WHERE name = 'dc_dave'")
        .execute(db.pool())
        .await
        .unwrap();
    let ran = run(
        &db.url(),
        &[
            "domain",
            "check",
            "--site-url",
            "https://new.example.test",
            "--rp-id",
            "localhost",
            "--related-origins",
            "https://new.example.test",
        ],
        "",
    )
    .await;
    assert_eq!(ran.code, Some(0), "{}", ran.all());
    assert!(
        ran.stdout.contains("0 of 3 passkeys would stop working"),
        "{}",
        ran.all()
    );

    // A key already of another RP ID is not a new loss: checking the settings
    // the site runs today reports none.
    seed_account(
        db.pool(),
        "dc_erin",
        "$argon2-placeholder",
        Some("old.example.test"),
    )
    .await;
    let ran = run(
        &db.url(),
        &["domain", "check", "--site-url", "http://localhost:3000"],
        "",
    )
    .await;
    assert_eq!(ran.code, Some(0), "{}", ran.all());
    assert!(
        ran.stdout.contains("0 of 4 passkeys would stop working"),
        "{}",
        ran.all()
    );
}

#[tokio::test]
async fn domain_check_refuses_settings_that_cannot_work() {
    let db = migrated("cli_domain_check_bad").await;
    let ran = run(
        &db.url(),
        &[
            "domain",
            "check",
            "--site-url",
            "https://new.example.test",
            "--rp-id",
            "old.example.test",
        ],
        "",
    )
    .await;
    assert_ne!(ran.code, Some(0), "{}", ran.all());
    assert!(ran.all().contains("WEBAUTHN_RP_ID"), "{}", ran.all());
}

/// What a port chosen beforehand costs, and what the fix buys: a port probed
/// free and released is taken by another process before the server binds it,
/// and the server cannot start there ("Address already in use"). That is the
/// race `Server::start` used to run on every start. It now asks for port 0 and
/// reads the port the server bound from its startup line, so there is no
/// window, and a server that starts reports a port nobody else holds.
#[tokio::test]
async fn a_server_binds_its_own_port_and_reports_it() {
    let db = migrated("cli_port_race").await;

    // The old window, closed by hand: a port another process holds when the
    // server binds it. The squatter takes its port from the kernel and keeps
    // it, so this setup has no window of its own.
    let squatter = StdListener::bind("0.0.0.0:0").expect("the squatter takes a port");
    let taken = squatter.local_addr().unwrap().port();
    let work = TempDir::new("serve-taken");
    let refused = tokio::time::timeout(
        Duration::from_secs(120),
        command(&db.url(), &work)
            .arg("serve")
            .env("PORT", taken.to_string())
            .output(),
    )
    .await
    .expect("serve exits when it cannot bind")
    .unwrap();
    assert!(!refused.status.success(), "serve cannot bind a taken port");
    assert!(
        String::from_utf8_lossy(&refused.stderr)
            .to_lowercase()
            .contains("address already in use")
            || String::from_utf8_lossy(&refused.stdout)
                .to_lowercase()
                .contains("address already in use"),
        "the refusal names the taken address"
    );
    drop(squatter);

    // The fix: the server picks the port and says which. It answers there, and
    // the port is held, so no other process can bind it.
    let server = Server::start(&db.url()).await;
    let port = bound_port(&format!(
        "bound=0.0.0.0:{}",
        server.base.rsplit(':').next().unwrap()
    ))
    .expect("the base address carries a port");
    assert_ne!(port, 0);
    assert!(
        StdListener::bind(("0.0.0.0", port)).is_err(),
        "the reported port is the one the server holds"
    );
    server.stop().await;
}

/// The way back in when nobody holds an administrator role is a command that
/// needs shell access (`user grant-role`, the same as `role-add`), and the
/// way out is refused for the last holder, with the reason.
#[tokio::test]
async fn grant_role_is_the_way_back_and_role_remove_keeps_the_last_administrator() {
    let _redis = IsolatedRedis::claim();
    let db = migrated("bg94_cli_recovery").await;

    let ran = run(
        &db.url(),
        &["user", "create", "rescuer"],
        &format!("{PASSWORD}\n"),
    )
    .await;
    assert_eq!(ran.code, Some(0), "{}", ran.all());
    let rescuer = account(db.pool(), "rescuer").await.unwrap();
    assert!(
        !rescuer.is_admin,
        "a new account holds no administrator role"
    );

    let ran = run(
        &db.url(),
        &["user", "grant-role", "rescuer", "administrator"],
        "",
    )
    .await;
    assert_eq!(ran.code, Some(0), "{}", ran.all());
    assert!(account(db.pool(), "rescuer").await.unwrap().is_admin);

    let ran = run(
        &db.url(),
        &["user", "role-remove", "rescuer", "administrator"],
        "",
    )
    .await;
    assert_ne!(ran.code, Some(0), "the last administrator keeps the role");
    assert!(
        ran.all()
            .contains("no active user holding an administrator role"),
        "{}",
        ran.all()
    );
    assert!(
        account(db.pool(), "rescuer").await.unwrap().is_admin,
        "the refused removal changed nothing"
    );
}
