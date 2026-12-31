#![allow(clippy::unwrap_used, clippy::expect_used)]
//! A stuck cron task is cut off, and a held lock says how old it is (B247).
//!
//! In the incident behind this, one run sat in a Redis queue pop (the v1
//! queue, since removed) for ten hours waiting on a Redis that had stopped
//! answering. Its heartbeat kept the lock alive, and every later tick was
//! skipped with nothing above debug in the log. These tests give a run a task
//! whose store never answers while its lock still works, and check that the
//! task is timed out, the run finishes and releases the lock straight away,
//! and the next run goes ahead. Then they plant a lock that has been held far
//! too long and check that the skip is logged at warn.
//!
//! Requires Postgres + Redis; runs in CI.

mod common;

use std::io::Write;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use common::{run_test, shared_app};
use trovato_kernel::cron::{CronResult, CronService};

/// Mirrors the private `CRON_LOCK_KEY` in `crates/kernel/src/cron/mod.rs`.
const CRON_LOCK_KEY: &str = "cron:lock";

/// Every test here takes and releases the one global cron lock, so they take
/// turns, in every process on the database, with `cron_scheduler_test` too.
static CRON_LOCK: common::SiteLock = common::SiteLock::new("cron");

async fn redis_conn() -> trovato_kernel::redis_conn::SharedConnection {
    use trovato_kernel::redis_conn::BoundedRedis;
    redis::Client::open(trovato_test_utils::env::redis_url())
        .unwrap()
        .bounded_connection()
        .await
        .expect("redis connection")
}

async fn clear_lock() {
    let _: () = redis::cmd("DEL")
        .arg(CRON_LOCK_KEY)
        .query_async(&mut redis_conn().await)
        .await
        .unwrap_or(());
}

async fn lock_holder() -> Option<String> {
    redis::cmd("GET")
        .arg(CRON_LOCK_KEY)
        .query_async(&mut redis_conn().await)
        .await
        .unwrap()
}

fn defer_clear_lock() {
    common::defer_cleanup(|| async { clear_lock().await });
}

/// A run with a task whose table never answers times that task out, finishes,
/// releases the lock at once, and leaves the next run free to go.
///
/// Before tasks had a bound, a task waiting on a store that had stopped
/// answering waited for ever and so did the run; with its heartbeat renewing
/// the lock, no other run could start. The task kept waiting here is
/// `cleanup_form_state_cache`, held behind a lock on its table.
#[test]
fn a_stuck_task_is_timed_out_and_the_next_run_proceeds() {
    run_test(async {
        // Held until the cleanups below have run: released at the end of the body,
        // this test's `DEL cron:lock` would land in the middle of the next test.
        CRON_LOCK.hold().await;
        let app = shared_app().await;
        clear_lock().await;
        defer_clear_lock();

        let mut cron = CronService::new(
            redis::Client::open(trovato_test_utils::env::redis_url()).unwrap(),
            app.db.clone(),
        );
        cron.set_task_timeout(Duration::from_secs(1));
        let cron = Arc::new(cron);

        // Nothing can delete from form_state_cache while this is held; readers
        // still can, so only the cleanup waits.
        let mut blocker = app.db.begin().await.unwrap();
        sqlx::query("LOCK TABLE form_state_cache IN SHARE MODE")
            .execute(&mut *blocker)
            .await
            .unwrap();

        let started = Instant::now();
        let first = tokio::time::timeout(Duration::from_secs(120), cron.run()).await;
        let holder = lock_holder().await;
        blocker.rollback().await.unwrap();
        let first = first.expect("the run never came back: a stuck task holds the whole run");
        eprintln!("first run: {first:?} in {:?}", started.elapsed());

        let CronResult::Completed { tasks_run, .. } = &first else {
            panic!("the run did not complete: {first:?}");
        };
        assert!(
            tasks_run
                .iter()
                .any(|t| t == "cleanup_form_state_cache:TIMEOUT"),
            "cleanup_form_state_cache was waiting on a table it could not reach, so it \
             must be recorded as timed out: {tasks_run:?}"
        );
        assert!(
            tasks_run
                .iter()
                .any(|t| t.starts_with("cleanup_temp_files")),
            "the tasks before the stuck one still ran: {tasks_run:?}"
        );

        // Released the moment the run returned, not left for the TTL.
        assert_eq!(
            holder, None,
            "a run cut short by a task timeout must give the lock back at once"
        );

        let second = tokio::time::timeout(Duration::from_secs(120), cron.run())
            .await
            .expect("the second run never came back");
        assert!(
            matches!(second, CronResult::Completed { .. }),
            "the next run must go ahead, not skip behind the stuck one: {second:?}"
        );
        assert_eq!(lock_holder().await, None);
    });
}

/// A `MakeWriter` that keeps everything logged, for the assertions below.
#[derive(Clone, Default)]
struct Captured(Arc<Mutex<Vec<u8>>>);

impl Write for Captured {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for Captured {
    type Writer = Captured;
    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}

/// What `run` logged, debug and up, with its result.
///
/// `run_test` polls the body on this thread, and a run logs its skips and its
/// last line from its own future rather than a spawned task, so a thread
/// default sees them.
async fn logged_by<T>(run: impl std::future::Future<Output = T>) -> (T, String) {
    common::scoped_subscribers_see_every_callsite();
    let captured = Captured::default();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(captured.clone())
        .with_max_level(tracing::Level::DEBUG)
        .with_ansi(false)
        .finish();
    let result = {
        let _default = tracing::subscriber::set_default(subscriber);
        run.await
    };
    let logged = String::from_utf8(captured.0.lock().unwrap().clone()).unwrap();
    (result, logged)
}

/// Plant a lock held by another run since `held_secs` ago, run cron, and
/// return the result, what it logged, and when the planted lock was taken.
async fn skip_behind(held_secs: i64) -> (CronResult, String, i64) {
    let app = shared_app().await;
    let since = chrono::Utc::now().timestamp() - held_secs;
    let holder = format!("elsewhere:4242:t{since}");
    let _: () = redis::cmd("SET")
        .arg(CRON_LOCK_KEY)
        .arg(&holder)
        .arg("EX")
        .arg(300)
        .query_async(&mut redis_conn().await)
        .await
        .unwrap();

    let cron = CronService::new(
        redis::Client::open(trovato_test_utils::env::redis_url()).unwrap(),
        app.db.clone(),
    );
    let (result, logged) = logged_by(cron.run()).await;
    (result, logged, since)
}

/// A lock held far longer than any run should take is a stuck holder, and the
/// skip says so at warn, with the age. Before, every skip was one `debug!`
/// line, which production does not show: ten hours of skipped ticks looked
/// like a quiet cron.
#[test]
fn a_skip_behind_a_lock_held_too_long_warns_with_its_age() {
    run_test(async {
        // Held until the cleanups below have run: released at the end of the body,
        // this test's `DEL cron:lock` would land in the middle of the next test.
        CRON_LOCK.hold().await;
        defer_clear_lock();

        let (result, logged, since) = skip_behind(2_000).await;
        // The run read the age somewhere between planting the lock and now, and
        // the clock moves on in between, so the right answer is a range.
        let upper = chrono::Utc::now().timestamp() - since;
        eprintln!("{logged}");
        assert!(matches!(result, CronResult::Skipped), "{result:?}");
        let warned = logged
            .lines()
            .find(|l| l.contains("WARN") && l.contains("cron lock has been held for"))
            .unwrap_or_else(|| panic!("no warn about the old lock in:\n{logged}"));
        let reported: i64 = warned
            .split("held_secs=")
            .nth(1)
            .and_then(|rest| rest.split_whitespace().next())
            .and_then(|n| n.parse().ok())
            .unwrap_or_else(|| panic!("the warn must name the lock's age: {warned}"));
        assert!(
            (2_000..=upper).contains(&reported),
            "the warn named {reported}s for a lock taken between 2000 and {upper} \
             seconds ago: {warned}"
        );
    });
}

/// An ordinary overlap, another run a few seconds in, stays at debug.
#[test]
fn a_skip_behind_a_fresh_lock_stays_at_debug() {
    run_test(async {
        // Held until the cleanups below have run: released at the end of the body,
        // this test's `DEL cron:lock` would land in the middle of the next test.
        CRON_LOCK.hold().await;
        defer_clear_lock();

        let (result, logged, _) = skip_behind(5).await;
        eprintln!("{logged}");
        assert!(matches!(result, CronResult::Skipped), "{result:?}");
        assert!(
            !logged.contains("WARN"),
            "an ordinary overlap is not worth a warn:\n{logged}"
        );
        assert!(
            logged.contains("DEBUG") && logged.contains("cron lock held by another instance"),
            "the overlap is still logged at debug:\n{logged}"
        );
    });
}

/// A cron run whose database read of the queue-runner setting cannot finish
/// times that read out, carries on, and gives the lock back.
///
/// The read sat outside every task bound, so a stalled database held the run,
/// and with it the cron lock, for as long as the stall lasted.
#[test]
fn a_stalled_queue_runner_config_read_is_timed_out() {
    run_test(async {
        CRON_LOCK.hold().await;
        let app = shared_app().await;
        clear_lock().await;
        defer_clear_lock();

        let mut cron = CronService::new(
            redis::Client::open(trovato_test_utils::env::redis_url()).unwrap(),
            app.db.clone(),
        );
        cron.set_task_timeout(Duration::from_secs(1));

        // Nothing can read site_config while this is held.
        let mut blocker = app.db.begin().await.unwrap();
        sqlx::query("LOCK TABLE site_config IN ACCESS EXCLUSIVE MODE")
            .execute(&mut *blocker)
            .await
            .unwrap();

        let result = tokio::time::timeout(Duration::from_secs(120), cron.run()).await;
        let holder = lock_holder().await;
        blocker.rollback().await.unwrap();

        let result = result.expect("the run never came back: a stalled read holds the whole run");
        let CronResult::Completed { tasks_run, .. } = &result else {
            panic!("the run did not complete: {result:?}");
        };
        assert!(
            tasks_run.iter().any(|t| t == "queue_runner_config:TIMEOUT"),
            "the stalled read must be recorded as timed out: {tasks_run:?}"
        );
        assert_eq!(holder, None, "the run must give the lock back at once");
    });
}

/// A slow run says which step was slow, and for how long (BG178).
///
/// `cron completed` gave one duration for the whole run and the list of its
/// tasks, so nobody could tell which of them had taken the time. The slow step
/// here is `cleanup_form_state_cache`, held behind a lock on its table until
/// its one second bound, so the run takes over a second and that step at least
/// as long: a timer never fires early.
#[test]
fn a_slow_run_names_its_slowest_step_and_its_time() {
    run_test(async {
        CRON_LOCK.hold().await;
        let app = shared_app().await;
        clear_lock().await;
        defer_clear_lock();

        let mut cron = CronService::new(
            redis::Client::open(trovato_test_utils::env::redis_url()).unwrap(),
            app.db.clone(),
        );
        cron.set_task_timeout(Duration::from_secs(1));

        let mut blocker = app.db.begin().await.unwrap();
        sqlx::query("LOCK TABLE form_state_cache IN SHARE MODE")
            .execute(&mut *blocker)
            .await
            .unwrap();
        let (result, logged) =
            logged_by(tokio::time::timeout(Duration::from_secs(120), cron.run())).await;
        blocker.rollback().await.unwrap();

        let result = result.expect("the run never came back");
        assert!(matches!(result, CronResult::Completed { .. }), "{result:?}");
        let line = logged
            .lines()
            .find(|l| l.contains("cron completed"))
            .unwrap_or_else(|| panic!("no `cron completed` line in:\n{logged}"));
        eprintln!("{line}");
        let ms: u64 = line
            .split_once("slowest=")
            .and_then(|(_, slowest)| slowest.split_once("cleanup_form_state_cache: "))
            .and_then(|(_, rest)| rest.split_once(" ms"))
            .and_then(|(ms, _)| ms.parse().ok())
            .unwrap_or_else(|| panic!("the line must name the slow step and its time: {line}"));
        assert!(ms >= 1_000, "the step was held for a second: {line}");
    });
}
