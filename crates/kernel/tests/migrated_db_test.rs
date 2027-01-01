#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! The databases of `common::migrated_db` are gone once their process is, and
//! those of a killed process once the next one starts.
//!
//! What is under test happens as a process exits, so the test runs its own
//! binary again as the process under test ([`as_child`]) and reads the
//! server's list of databases from outside it. Requires Postgres.

mod common;

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

use sqlx::{AssertSqlSafe, Connection, PgConnection};

/// Set for a child, to how it ends.
const ROLE: &str = "TROVATO_MIGRATED_DB_TEST_ROLE";
/// What a child prints before the name of its database.
const MARK: &str = "scratch database: ";

/// How many databases a child hands over to be dropped as it exits: more than
/// the four the exit drops at once, so that a thread there takes a second one.
const EXIT_DATABASES: i64 = 5;

/// Take a migrated database, and [`EXIT_DATABASES`] that are dropped only as
/// the process exits, say the first one's name, and end as `role` says.
///
/// One of those is copied file by file, the kind `config_import_test` takes,
/// and the rest are empty: the exit drops any database alike, but a migrated
/// one is some 900 files, and Postgres syncs each of them to disk. How long
/// that takes is up to the disk, so this test makes no more of them than it
/// checks. The file copy comes first because it waits for a checkpoint, which
/// syncs every database made just before it.
async fn as_child(role: &str) {
    common::migrated_db::migrated_scratch_file_copy("childexit")
        .await
        .drop_at_exit();
    let db = common::migrated_db::migrated_scratch_db("child").await;
    let empty = format!("{}_childempty", run_tag(db.name()));
    for _ in 1..EXIT_DATABASES {
        trovato_test_utils::ScratchDb::create(&empty)
            .await
            .drop_at_exit();
    }
    println!("\n{MARK}{}", db.name());
    assert_ne!(role, "fail", "this child fails on purpose");
    // Until the parent closes the pipe, or kills this process.
    let _ = std::io::stdin().read_to_end(&mut Vec::new());
}

/// The tag of the run that made the database `name`.
fn run_tag(name: &str) -> &str {
    name.split('_').nth(1).unwrap()
}

/// Close stdin and reap the child even if a parent assertion unwinds.
/// Otherwise the child could still be using databases during cleanup.
struct Running(Child);

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.wait();
    }
}

/// The name by which this binary knows the test `name` of this file.
fn full_name(name: &str) -> String {
    // Without the crate's own name: the test's name in this target is bare,
    // and has this file's name before it in CI's bundle of targets.
    match module_path!().split_once("::") {
        Some((_, module)) => format!("{module}::{name}"),
        None => name.to_string(),
    }
}

/// A child running the process test, which ends as `role` says.
fn start(role: &str) -> Running {
    let test = full_name("no_run_leaves_a_database_behind");
    let child = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", &test, "--nocapture"])
        .env(ROLE, role)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("run this binary again");
    Running(child)
}

/// The tag of `child`'s run, once it has all its databases.
fn ready(child: &mut Child, which: &str) -> String {
    let mut out = BufReader::new(child.stdout.take().unwrap());
    let name = out
        .by_ref()
        .lines()
        .map_while(Result::ok)
        .find_map(|line| line.strip_prefix(MARK).map(str::to_string))
        .unwrap_or_else(|| panic!("the {which} child ended without a database"));
    // Keep reading, so that the child never writes to a closed pipe.
    std::thread::spawn(move || std::io::copy(&mut out, &mut std::io::sink()));
    let tag = run_tag(&name).to_string();
    clean_up_prefix(format!("trovato_{tag}_"));
    tag
}

/// How many databases the run `tag` has on the server.
async fn count(admin: &mut PgConnection, tag: &str) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM pg_database WHERE starts_with(datname, $1)")
        .bind(format!("trovato_{tag}_"))
        .fetch_one(admin)
        .await
        .unwrap()
}

/// Only after all assertions, remove anything this test still owns.
fn clean_up_prefix(prefix: String) {
    common::defer_cleanup(move || async move {
        let mut admin = PgConnection::connect(&trovato_test_utils::env::database_url())
            .await
            .unwrap();
        let names: Vec<String> =
            sqlx::query_scalar("SELECT datname FROM pg_database WHERE starts_with(datname, $1)")
                .bind(prefix)
                .fetch_all(&mut admin)
                .await
                .unwrap();
        trovato_test_utils::login_role::act_as_login_role(&mut admin)
            .await
            .unwrap();
        for name in names {
            trovato_test_utils::login_role::force_drop(&mut admin, &name)
                .await
                .unwrap();
        }
    });
}

#[test]
fn parent_panic_cleans_up_leftovers() {
    // Outside the scratch run namespace so no concurrent run can help.
    let tag = uuid::Uuid::now_v7().simple().to_string()[12..].to_string();
    let result = std::panic::catch_unwind(|| {
        common::run_test(async {
            clean_up_prefix(format!("trovato_{tag}_"));
            trovato_test_utils::ScratchDb::create(&tag)
                .await
                .drop_at_exit();
            panic!("parent assertion failed");
        });
    });
    assert_eq!(
        result.unwrap_err().downcast_ref::<&str>(),
        Some(&"parent assertion failed")
    );
    common::run_test(async {
        let mut admin = PgConnection::connect(&trovato_test_utils::env::database_url())
            .await
            .unwrap();
        assert_eq!(count(&mut admin, &tag).await, 0);
    });
}

/// The cleanup also works while autovacuum is in the database.
///
/// PostgreSQL then refuses `WITH (FORCE)` to a role that is no superuser, and
/// the role of the tests can neither call a worker nor make another role whose
/// session would be refused the same way. So the test above runs again as a
/// child whose server is [`RefusingServer`], which refuses every forced drop
/// in PostgreSQL's words and passes everything else on.
#[test]
fn a_refused_forced_drop_still_cleans_up_leftovers() {
    let server = RefusingServer::start();
    let child = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            &full_name("parent_panic_cleans_up_leftovers"),
            "--nocapture",
        ])
        .env("DATABASE_URL", &server.url)
        .output()
        .expect("run this binary again");
    let said = format!(
        "{}{}",
        String::from_utf8_lossy(&child.stdout),
        String::from_utf8_lossy(&child.stderr)
    );
    assert!(child.status.success(), "{said}");
    assert!(said.contains("1 passed"), "the child ran the test: {said}");
    // The cleanup is on the tests' database; the drop as the child exits, on
    // `postgres`, comes too late for what the child checks.
    let refused = server.refused.lock().unwrap().clone();
    assert!(
        refused.contains(&server.database),
        "the cleanup's drop was refused, not only {refused:?}: {said}"
    );
}

/// The server of `DATABASE_URL` behind a relay that answers each
/// `DROP DATABASE ... WITH (FORCE)` itself, as PostgreSQL does while an
/// autovacuum worker is in the database.
struct RefusingServer {
    /// `DATABASE_URL` with the relay's address.
    url: String,
    /// The database that URL names.
    database: String,
    /// The database each refused connection was to.
    refused: Arc<Mutex<Vec<String>>>,
    address: SocketAddr,
    stop: Arc<AtomicBool>,
    accepting: Option<JoinHandle<()>>,
}

impl Drop for RefusingServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        // Wakes the accept, which then ends and closes the listener.
        if TcpStream::connect(self.address).is_ok()
            && let Some(accepting) = self.accepting.take()
        {
            let _ = accepting.join();
        }
    }
}

impl RefusingServer {
    fn start() -> Self {
        let url = trovato_test_utils::env::database_url();
        let options: sqlx::postgres::PgConnectOptions = url.parse().unwrap();
        let upstream = (options.get_host().to_string(), options.get_port());
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        // `scheme://login@host:port/name?query`: only host and port change.
        let (scheme, rest) = url.split_once("://").unwrap();
        let (authority, path) = rest.split_once('/').unwrap();
        let login = authority
            .rsplit_once('@')
            .map_or(String::new(), |(login, _)| format!("{login}@"));
        let refused = Arc::new(Mutex::new(Vec::new()));
        let record = Arc::clone(&refused);
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = Arc::clone(&stop);
        let accepting = std::thread::spawn(move || {
            for client in listener.incoming().map_while(Result::ok) {
                if stopped.load(Ordering::SeqCst) {
                    break;
                }
                let server = TcpStream::connect((upstream.0.as_str(), upstream.1)).unwrap();
                let record = Arc::clone(&record);
                // An error is a side that closed: the other is closed too.
                std::thread::spawn(move || {
                    let _ = relay(&client, &server, &record);
                    let _ = server.shutdown(Shutdown::Both);
                    let _ = client.shutdown(Shutdown::Both);
                });
            }
        });
        Self {
            url: format!("{scheme}://{login}{address}/{path}"),
            database: options.get_database().unwrap().to_string(),
            refused,
            address,
            stop,
            accepting: Some(accepting),
        }
    }
}

/// Pass the messages of one connection on, but refuse the forced drops.
fn relay(
    mut client: &TcpStream,
    mut server: &TcpStream,
    refused: &Mutex<Vec<String>>,
) -> std::io::Result<()> {
    // The first message has no type byte. A client may first ask for TLS (a
    // message of this code), which the relay could not read: `N`, no.
    const TLS_REQUEST: [u8; 4] = 80_877_103_u32.to_be_bytes();
    let mut startup = read_body(client)?;
    if startup == TLS_REQUEST {
        client.write_all(b"N")?;
        startup = read_body(client)?;
    }
    server.write_all(&message(None, &startup))?;
    // After the version: names and values in turn, each ended by a zero.
    let fields: Vec<&[u8]> = startup[4..].split(|b| *b == 0).collect();
    let database = fields
        .chunks(2)
        .find(|field| field[0] == b"database")
        .map_or(String::new(), |field| {
            String::from_utf8_lossy(field[1]).into_owned()
        });
    let (mut answers, mut back) = (server.try_clone()?, client.try_clone()?);
    std::thread::spawn(move || {
        let _ = std::io::copy(&mut answers, &mut back);
        let _ = back.shutdown(Shutdown::Both);
    });
    loop {
        let mut kind = [0];
        client.read_exact(&mut kind)?;
        let body = read_body(client)?;
        // `Q` is a whole statement. `P` begins one that ends with a sync, `S`,
        // and has a name before the text. A statement that only writes of a
        // forced drop, in a string, is none.
        let text = match kind[0] {
            b'Q' => body.split(|b| *b == 0).next(),
            b'P' => body.split(|b| *b == 0).nth(1),
            _ => None,
        };
        let forced = text
            .is_some_and(|sql| sql.starts_with(b"DROP DATABASE") && sql.ends_with(b"WITH (FORCE)"));
        if !forced {
            server.write_all(&message(Some(kind[0]), &body))?;
            continue;
        }
        while !matches!(kind[0], b'S' | b'Q') {
            client.read_exact(&mut kind)?;
            read_body(client)?;
        }
        refused.lock().unwrap().push(database.clone());
        // The server waits for a statement, so nothing else writes to the
        // client now: the error, then ready for the next one.
        client.write_all(&message(
            Some(b'E'),
            b"SERROR\0VERROR\0C42501\0Mpermission denied to terminate process\0\0",
        ))?;
        client.write_all(&message(Some(b'Z'), b"I"))?;
    }
}

/// The body of the next message, after its length, which counts itself.
fn read_body(mut from: &TcpStream) -> std::io::Result<Vec<u8>> {
    let mut length = [0; 4];
    from.read_exact(&mut length)?;
    let mut body = vec![0; u32::from_be_bytes(length) as usize - 4];
    from.read_exact(&mut body)?;
    Ok(body)
}

/// A message as it goes over the wire.
fn message(kind: Option<u8>, body: &[u8]) -> Vec<u8> {
    let mut bytes: Vec<u8> = kind.into_iter().collect();
    bytes.extend(u32::try_from(body.len() + 4).unwrap().to_be_bytes());
    bytes.extend(body);
    bytes
}

#[test]
fn no_run_leaves_a_database_behind() {
    common::run_test(check_runs());
}

async fn check_runs() {
    if let Ok(role) = std::env::var(ROLE) {
        return as_child(&role).await;
    }
    let mut admin = PgConnection::connect(&trovato_test_utils::env::database_url())
        .await
        .unwrap();

    // The template the operator command line tests used to leave, as an old
    // run made it: the id says 2024.
    let former = format!(
        "trovato_cli_migrated_template_01900000{}",
        &uuid::Uuid::now_v7().simple().to_string()[8..]
    );
    clean_up_prefix(former.clone());
    sqlx::query(AssertSqlSafe(format!("CREATE DATABASE {former}")))
        .execute(&mut admin)
        .await
        .unwrap();

    // Side by side: neither has anything of the other's to clear.
    let Running(ref mut living) = start("wait");
    let Running(ref mut killed) = start("wait");
    let living_tag = ready(living, "living");
    let killed_tag = ready(killed, "killed");
    assert_eq!(
        count(&mut admin, &living_tag).await,
        1 + EXIT_DATABASES,
        "its databases"
    );
    assert_eq!(
        count(&mut admin, &killed_tag).await,
        1 + EXIT_DATABASES,
        "its databases"
    );
    killed.kill().unwrap();
    killed.wait().unwrap();
    // The server notices the closed connection in its own time, and until
    // then the killed run still counts as a living one.
    loop {
        let held: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM pg_locks WHERE locktype = 'advisory' \
             AND granted AND objid = hashtext($1)::oid)",
        )
        .bind(&killed_tag)
        .fetch_one(&mut admin)
        .await
        .unwrap();
        if !held {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }

    // The next run, at once: it clears what the killed one left, leaves the
    // living one alone, and clears its own although it fails.
    let Running(ref mut failing) = start("fail");
    let failing_tag = ready(failing, "failing");
    assert!(!failing.wait().unwrap().success(), "this child fails");
    assert_eq!(count(&mut admin, &killed_tag).await, 0, "the killed run");
    assert_eq!(count(&mut admin, &failing_tag).await, 0, "the failed run");
    assert_eq!(
        count(&mut admin, &living_tag).await,
        1 + EXIT_DATABASES,
        "the living run"
    );
    let former_left: bool =
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM pg_database WHERE datname = $1)")
            .bind(&former)
            .fetch_one(&mut admin)
            .await
            .unwrap();
    assert!(!former_left, "a template of the former name");

    drop(living.stdin.take());
    assert!(living.wait().unwrap().success(), "this child passes");
    assert_eq!(count(&mut admin, &living_tag).await, 0, "the passed run");
}

/// The databases on the server whose name starts with `prefix`.
async fn named(admin: &mut PgConnection, prefix: &str) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT datname::text FROM pg_database WHERE starts_with(datname, $1) ORDER BY datname",
    )
    .bind(prefix)
    .fetch_all(admin)
    .await
    .unwrap()
}

/// A standing template is built once for all who ask, is there under its name
/// only once it is complete, and goes when it is old and nobody holds it. A
/// database that only has such a name stays.
#[test]
fn a_standing_template_is_built_once_and_whole() {
    use std::sync::atomic::AtomicUsize;
    use trovato_test_utils::{ScratchDb, ScratchRun, standing_template};

    common::run_test(async {
        let id = uuid::Uuid::now_v7().simple().to_string();
        let prefix = format!("trovato_standing_probe{id}");
        clean_up_prefix(prefix.clone());
        let mut admin = PgConnection::connect(&trovato_test_utils::env::database_url())
            .await
            .unwrap();
        // Databases that no process holds: a template made in 1970, one made
        // now, and two that are somebody else's, whatever they are called.
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        for (name, comment) in [
            ("old", Some("trovato standing template, made 7".to_string())),
            (
                "young",
                Some(format!("trovato standing template, made {now}")),
            ),
            ("bare", None),
            ("noted", Some("7".to_string())),
        ] {
            let name = format!("{prefix}{name}");
            sqlx::query(AssertSqlSafe(format!("CREATE DATABASE {name}")))
                .execute(&mut admin)
                .await
                .unwrap();
            if let Some(comment) = comment {
                let sql = format!("COMMENT ON DATABASE {name} IS '{comment}'");
                sqlx::query(AssertSqlSafe(sql))
                    .execute(&mut admin)
                    .await
                    .unwrap();
            }
        }
        let run = ScratchRun::begin_scratch_run().await;
        let key = format!("probe{id}new");

        let broken = {
            let key = key.clone();
            tokio::spawn(async move {
                let run = ScratchRun::begin_scratch_run().await;
                standing_template(&run, &key, |_| async { panic!("this build fails") }).await
            })
        };
        assert!(broken.await.is_err());
        assert!(
            !named(&mut admin, &prefix)
                .await
                .contains(&format!("{prefix}new")),
            "a build that failed keeps nothing"
        );

        let builds = AtomicUsize::new(0);
        let build = |pool: sqlx::PgPool| {
            builds.fetch_add(1, Ordering::SeqCst);
            async move {
                sqlx::raw_sql("CREATE TABLE probe (n int); INSERT INTO probe VALUES (7)")
                    .execute(&pool)
                    .await
                    .unwrap();
            }
        };
        let (one, two) = tokio::join!(
            standing_template(&run, &key, build),
            standing_template(&run, &key, build)
        );
        assert_eq!(one, two);
        assert_eq!(builds.load(Ordering::SeqCst), 1, "one of them built it");
        let mut left = named(&mut admin, &prefix).await;
        left.sort();
        assert_eq!(
            left,
            ["bare", "new", "noted", "young"].map(|name| format!("{prefix}{name}")),
            "the old template alone goes"
        );

        let copy = ScratchDb::create_from_template(&run.scratch_label("probe"), &one).await;
        let n: i32 = sqlx::query_scalar("SELECT n FROM probe")
            .fetch_one(copy.pool())
            .await
            .unwrap();
        assert_eq!(n, 7);
    });
}
