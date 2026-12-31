#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Precise timers beside cron (B278): the scheduler loop against the real
//! Postgres.
//!
//! Every test builds its own `TimerService` instances over the shared
//! database, scoped to an owner made for that test (`set_owner_scope`), so a
//! scheduler here never claims another test's timers, and handlers are Rust
//! closures registered for that owner. The plugin side (`tap_timer`, the
//! `timer` host interface and its capability) is in `timer_plugin_test.rs`.
//!
//! No test here measures how fast the machine is. A stall between a claim and
//! its handler is the runner's, not the scheduler's, so the tests compare what
//! happened with the schedule and with the other events that could have caused
//! it, and they wait for a state rather than for a number of milliseconds. A
//! plain sleep is left only where sleeping longer cannot fail the test: it gives
//! a wrong scheduler time to show itself, holds a handler open, or lets the
//! scheduler's copy of a setting age.
//!
//! Nothing but the wake-up a test is about can wake its loop: the safety
//! recheck is a day away, the loop listens on a channel of its own, and this
//! process's writes for other owners pass it by.

mod common;

use std::collections::HashMap;
use std::future::{Future, ready};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::{DateTime, Utc};
use sqlx::PgPool;
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use trovato_kernel::timer::{
    FiredTimer, KERNEL_OWNER, KernelHandler, MAX_ATTEMPTS, NOTIFY_CHANNEL, TimerRefused,
    TimerRequest, TimerService, TimerSettings,
};

/// How long to wait for something that must happen before calling it a hang.
const HANG: Duration = Duration::from_secs(120);

/// Look every 20 ms until `check` finds something, and return it.
async fn eventually<T, F, Fut>(what: &str, mut check: F) -> T
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Option<T>>,
{
    let until = tokio::time::Instant::now() + HANG;
    loop {
        if let Some(found) = check().await {
            return found;
        }
        assert!(
            tokio::time::Instant::now() < until,
            "still waiting after {HANG:?}: {what}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// An owner no other test uses.
fn owner() -> String {
    format!("t_{}", &Uuid::new_v4().simple().to_string()[..12])
}

/// Remove the owner's timers when the test ends, pass or fail.
fn cleanup(pool: &PgPool, owner: &str) {
    let pool = pool.clone();
    let owner = owner.to_string();
    common::defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM scheduled_timer WHERE owner = $1")
            .bind(owner)
            .execute(&pool)
            .await;
    });
}

/// Test throttles: a one-second minimum repeat so cadence tests run in
/// seconds; the rest as shipped.
fn test_settings() -> TimerSettings {
    TimerSettings {
        min_repeat_secs: 1,
        ..TimerSettings::default()
    }
}

/// A service scoped to `owner`, with test throttles, that only `owner`'s timers
/// and a `NOTIFY` on the channel named `owner` wake.
fn service(pool: &PgPool, owner: &str) -> Arc<TimerService> {
    let timers = Arc::new(TimerService::new(pool.clone(), None));
    timers.set_owner_scope(Some(vec![owner.to_string()]));
    timers.set_settings_override(Some(test_settings()));
    timers.set_notify_channel(Some(owner.to_string()));
    timers.set_safety_recheck(Duration::from_secs(86_400));
    timers
}

/// Every fire a handler saw: name, when it was due, when it was claimed, and
/// which service ran it. Not when the handler ran: that says how busy the
/// machine was, not what the scheduler did.
#[derive(Debug, Clone)]
struct Fire {
    name: String,
    run_at: DateTime<Utc>,
    fired_at: DateTime<Utc>,
    by: usize,
    attempt: i32,
}

type Log = Arc<Mutex<Vec<Fire>>>;

/// A handler that records each fire in `log` as service `by`.
fn recorder(log: &Log, by: usize) -> KernelHandler {
    let log = log.clone();
    Arc::new(move |t: FiredTimer| {
        let log = log.clone();
        Box::pin(async move {
            log.lock().unwrap().push(Fire {
                name: t.name,
                run_at: t.run_at,
                fired_at: t.fired_at,
                by,
                attempt: t.attempt,
            });
            Ok(())
        })
    })
}

/// Start the loop; returns its token and handle.
fn start(timers: &Arc<TimerService>) -> (CancellationToken, tokio::task::JoinHandle<()>) {
    let token = CancellationToken::new();
    let handle = tokio::spawn(timers.clone().run_scheduler(token.clone()));
    (token, handle)
}

async fn stop(token: CancellationToken, handle: tokio::task::JoinHandle<()>) {
    token.cancel();
    tokio::time::timeout(HANG, handle)
        .await
        .expect("the scheduler stops")
        .expect("the scheduler did not panic");
}

/// The next whole second at least `secs` from now, as Unix seconds.
fn in_secs(secs: i64) -> i64 {
    Utc::now().timestamp() + secs
}

fn request(name: &str, run_at: i64) -> TimerRequest {
    TimerRequest {
        name: name.to_string(),
        run_at,
        repeat_secs: None,
        payload: serde_json::json!({}),
    }
}

/// Wait until `log` has at least `n` fires.
async fn wait_for(log: &Log, n: usize) {
    eventually(&format!("{n} fires"), || {
        ready((log.lock().unwrap().len() >= n).then_some(()))
    })
    .await;
}

/// Wait until the loop is asleep for far longer than [`HANG`], and return when
/// that sleep ends. A timer that fires soon after was found by a wake-up.
async fn long_asleep(timers: &TimerService) -> DateTime<Utc> {
    eventually("the loop sleeps with nothing due soon", || {
        let most = Utc::now() + chrono::Duration::minutes(10);
        ready(timers.sleeping_until().filter(|at| *at > most))
    })
    .await
}

/// Tell the loop listening on `channel` that a timer is due at `at`, as a
/// write's own transaction does.
async fn notify(tx: &mut sqlx::Transaction<'_, sqlx::Postgres>, channel: &str, at: DateTime<Utc>) {
    sqlx::query("SELECT pg_notify($1, $2)")
        .bind(channel)
        .bind(at.timestamp_millis().to_string())
        .execute(&mut **tx)
        .await
        .unwrap();
}

/// Whole Unix seconds as a time.
fn at_secs(secs: i64) -> DateTime<Utc> {
    DateTime::from_timestamp(secs, 0).unwrap()
}

async fn status(pool: &PgPool, owner: &str, name: &str) -> Option<(String, i32, Option<String>)> {
    sqlx::query_as(
        "SELECT status, attempts, last_error FROM scheduled_timer WHERE owner = $1 AND name = $2",
    )
    .bind(owner)
    .bind(name)
    .fetch_optional(pool)
    .await
    .unwrap()
}

/// A timer fires once, for its own time and not before it. How long the loop
/// sleeps is `the_loop_sleeps_until_the_next_timer_is_due`.
#[test]
fn a_timer_fires_when_it_is_due() {
    common::run_test(async {
        let app = common::shared_app().await;
        let owner = owner();
        cleanup(&app.db, &owner);
        let timers = service(&app.db, &owner);
        let log: Log = Arc::default();
        timers.register_handler(&owner, "soon", recorder(&log, 0));
        let (token, handle) = start(&timers);
        long_asleep(&timers).await;

        let at = in_secs(2);
        let set = timers.set(&owner, &request("soon", at)).await.expect("set");
        assert_eq!(set.run_at, at_secs(at), "to the second");
        wait_for(&log, 1).await;
        stop(token, handle).await;

        let fires = log.lock().unwrap().clone();
        assert_eq!(fires.len(), 1, "fired once: {fires:?}");
        assert_eq!(fires[0].run_at, at_secs(at), "for its own time");
        assert!(
            fires[0].fired_at >= fires[0].run_at,
            "fired before it was due: {fires:?}"
        );
        assert!(
            status(&app.db, &owner, "soon").await.is_none(),
            "a one-shot timer is gone once it succeeds"
        );
    });
}

/// The loop sleeps until the next timer is due: not past it, and not in short
/// naps until it comes. Read from the sleep itself, half an hour of it, so
/// nothing here depends on when the runner gets to look or to a handler.
#[test]
fn the_loop_sleeps_until_the_next_timer_is_due() {
    common::run_test(async {
        let app = common::shared_app().await;
        let owner = owner();
        cleanup(&app.db, &owner);
        let timers = service(&app.db, &owner);
        let (token, handle) = start(&timers);
        let idle = long_asleep(&timers).await;

        let before: DateTime<Utc> = sqlx::query_scalar("SELECT clock_timestamp()")
            .fetch_one(&app.db)
            .await
            .unwrap();
        let due = at_secs(in_secs(1800));
        timers
            .set(&owner, &request("next", due.timestamp()))
            .await
            .unwrap();
        // A sleep that ends before the idle one is one taken for the timer.
        let wakes = eventually("the loop sleeps for the timer", || {
            ready(timers.sleeping_until().filter(|at| *at < idle))
        })
        .await;
        let after = Utc::now();
        stop(token, handle).await;

        // The loop asks how long is left, then sleeps that long, so a stall
        // between the two moves its wake-up by as much. Both happened between
        // `before` and `after`: that span, and 2 ms of rounding, is the most a
        // right scheduler can be out by, however slow the machine.
        let most = due + (after - before) + chrono::Duration::milliseconds(2);
        assert!(
            wakes <= most,
            "sleeps until {wakes} for a timer due {due}, past {most}"
        );
        // Short only by what the server's clock and the database's differ.
        assert!(
            wakes >= due - chrono::Duration::seconds(1),
            "sleeps only until {wakes} for a timer due {due}"
        );
    });
}

/// Two schedulers on one database: every timer fires exactly once.
#[test]
fn two_schedulers_fire_each_timer_exactly_once() {
    common::run_test(async {
        let app = common::shared_app().await;
        let owner = owner();
        cleanup(&app.db, &owner);
        let log: Log = Arc::default();
        let a = service(&app.db, &owner);
        let b = service(&app.db, &owner);
        // Listening where timers are written, as servers do, so each hears of
        // the other's next slot and both race for it.
        a.set_notify_channel(None);
        b.set_notify_channel(None);
        // Room for every timer at once on either server, so both race for all.
        let wide = TimerSettings {
            max_concurrent: 50,
            ..test_settings()
        };
        a.set_settings_override(Some(wide));
        b.set_settings_override(Some(wide));
        a.register_handler(&owner, "t", recorder(&log, 0));
        b.register_handler(&owner, "t", recorder(&log, 1));
        let (ta, ha) = start(&a);
        let (tb, hb) = start(&b);

        // Thirty one-shot timers due in the same second, and one repeating
        // every second.
        let at = in_secs(2);
        for i in 0..30 {
            a.set(&owner, &request(&format!("t:{i}"), at))
                .await
                .unwrap();
        }
        let repeating = TimerRequest {
            repeat_secs: Some(1),
            ..request("t:every", at)
        };
        b.set(&owner, &repeating).await.unwrap();
        // Each one-shot timer is recorded as done, so none can fire again, and
        // the repeating one has had three slots. Stopping waits for the
        // handlers still running, so a double fire is in the log by then.
        eventually("every one-shot timer is done", || async {
            let left: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM scheduled_timer WHERE owner = $1 AND name <> 't:every'",
            )
            .bind(&owner)
            .fetch_one(&app.db)
            .await
            .unwrap();
            (left == 0).then_some(())
        })
        .await;
        eventually("three fires of the repeating timer", || {
            let fires = log.lock().unwrap();
            ready((fires.iter().filter(|f| f.name == "t:every").count() >= 3).then_some(()))
        })
        .await;
        timers_cancel(&a, &owner, "t:every").await;
        stop(ta, ha).await;
        stop(tb, hb).await;

        let fires = log.lock().unwrap().clone();
        let mut per_name: HashMap<String, usize> = HashMap::new();
        for f in fires.iter().filter(|f| f.name != "t:every") {
            *per_name.entry(f.name.clone()).or_default() += 1;
        }
        assert_eq!(
            per_name.len(),
            30,
            "every one-shot timer fired: {per_name:?}"
        );
        assert!(
            per_name.values().all(|n| *n == 1),
            "each exactly once: {per_name:?}"
        );
        // The repeating timer: one fire per slot, never two for the same one.
        let mut slots: HashMap<i64, usize> = HashMap::new();
        for f in fires.iter().filter(|f| f.name == "t:every") {
            *slots.entry(f.run_at.timestamp()).or_default() += 1;
        }
        assert!(
            slots.len() >= 3,
            "the repeating timer kept firing: {slots:?}"
        );
        assert!(
            slots.values().all(|n| *n == 1),
            "one fire per slot: {slots:?}"
        );
        let by: std::collections::HashSet<usize> = fires.iter().map(|f| f.by).collect();
        eprintln!("fired by servers {by:?}: {} fires", fires.len());
    });
}

async fn timers_cancel(timers: &TimerService, owner: &str, name: &str) {
    timers.cancel(owner, name).await.unwrap();
}

/// A loop asleep until a far timer wakes for an earlier one registered by
/// another server, through Postgres `NOTIFY`.
#[test]
fn registering_an_earlier_timer_wakes_a_sleeping_loop() {
    common::run_test(async {
        let app = common::shared_app().await;
        let owner = owner();
        cleanup(&app.db, &owner);
        let log: Log = Arc::default();
        let sleeper = service(&app.db, &owner);
        sleeper.register_handler(&owner, "w", recorder(&log, 0));
        sleeper
            .set(&owner, &request("w:far", in_secs(3600)))
            .await
            .unwrap();
        let (token, handle) = start(&sleeper);

        // Twice, because the loop also looks once when its `LISTEN` connection
        // comes up, and that may be what finds the first. Only a `NOTIFY` can
        // tell it of the second.
        for (n, name) in [(1, "w:near:1"), (2, "w:near:2")] {
            long_asleep(&sleeper).await;
            // Another server's write as it reaches this process: the row and
            // its NOTIFY in one transaction, with none of the in-process
            // wake-up a write through this process's `TimerService` adds.
            let at = in_secs(-1);
            let mut tx = app.db.begin().await.unwrap();
            sqlx::query(
                "INSERT INTO scheduled_timer (owner, name, run_at, slot_at) \
                 VALUES ($1, $2, to_timestamp($3), to_timestamp($3))",
            )
            .bind(&owner)
            .bind(name)
            .bind(at as f64)
            .execute(&mut *tx)
            .await
            .unwrap();
            notify(&mut tx, &owner, at_secs(at)).await;
            tx.commit().await.unwrap();
            wait_for(&log, n).await;
            // The loop looks again when the handler is done, too: let it.
            eventually("the fire is recorded", || async {
                status(&app.db, &owner, name).await.is_none().then_some(())
            })
            .await;
        }
        stop(token, handle).await;

        let names: Vec<String> = log.lock().unwrap().iter().map(|f| f.name.clone()).collect();
        assert_eq!(names, ["w:near:1", "w:near:2"], "each once, in order");
    });
}

/// Setting a timer tells every server on the channel their loops listen on.
#[test]
fn setting_a_timer_notifies_the_other_servers() {
    common::run_test(async {
        let app = common::shared_app().await;
        let owner = owner();
        cleanup(&app.db, &owner);
        let mut server = sqlx::postgres::PgListener::connect_with(&app.db)
            .await
            .unwrap();
        server.listen(NOTIFY_CHANNEL).await.unwrap();
        // A time no other test's write carries, to tell this one's by.
        let at = in_secs(3600 + i64::from(Uuid::new_v4().as_fields().0));
        service(&app.db, &owner)
            .set(&owner, &request("n", at))
            .await
            .unwrap();
        let told =
            async { while server.recv().await.unwrap().payload() != (at * 1000).to_string() {} };
        tokio::time::timeout(HANG, told)
            .await
            .expect("the write's NOTIFY arrives");
    });
}

/// The slot `owner`'s timer `name` is scheduled for once the fire for the
/// slot `after` has been recorded.
async fn next_slot(pool: &PgPool, owner: &str, name: &str, after: DateTime<Utc>) -> DateTime<Utc> {
    eventually("the fire is recorded and the next slot set", || async {
        let (run_at, slot_at): (DateTime<Utc>, DateTime<Utc>) = sqlx::query_as(
            "SELECT run_at, slot_at FROM scheduled_timer \
             WHERE owner = $1 AND name = $2 AND status = 'scheduled'",
        )
        .bind(owner)
        .bind(name)
        .fetch_optional(pool)
        .await
        .unwrap()?;
        assert_eq!(run_at, slot_at, "due at its slot");
        (slot_at != after).then_some(slot_at)
    })
    .await
}

/// A repeating timer keeps its cadence from its schedule, and after an
/// outage fires once for the slots it missed, not once each.
///
/// The interval is an hour and the outage ends halfway through one, so which
/// slot comes next does not depend on how long a fire takes. The test does not
/// wait for the hour: it moves the whole schedule back until the next slot is
/// at hand, which to the scheduler is the same as the time having passed.
/// `a_repeating_timer_fires_slot_after_slot` leaves the schedule alone.
#[test]
fn a_repeating_timer_keeps_its_cadence_and_fires_once_after_an_outage() {
    common::run_test(async {
        let app = common::shared_app().await;
        let owner = owner();
        cleanup(&app.db, &owner);
        let log: Log = Arc::default();
        let timers = service(&app.db, &owner);
        timers.register_handler(&owner, "r", recorder(&log, 0));

        // Five slots missed while no scheduler ran: from four and a half hours
        // ago to half an hour ago.
        let hour = chrono::Duration::hours(1);
        let first = at_secs(in_secs(-(4 * 3600 + 1800)));
        let every = TimerRequest {
            repeat_secs: Some(3600),
            ..request("r", first.timestamp())
        };
        timers.set(&owner, &every).await.unwrap();
        let (token, handle) = start(&timers);
        assert_eq!(
            next_slot(&app.db, &owner, "r", first).await,
            first + hour * 5,
            "after the outage, the first slot still ahead on the original grid"
        );
        // The loop looked again and found nothing more to catch up on.
        long_asleep(&timers).await;
        let mut slots = vec![first];
        let fired = |log: &Log| -> Vec<DateTime<Utc>> {
            log.lock().unwrap().iter().map(|f| f.run_at).collect()
        };
        assert_eq!(fired(&log), slots, "the missed slots fire once");

        for _ in 0..3 {
            let slot = at_secs(in_secs(1));
            let mut tx = app.db.begin().await.unwrap();
            sqlx::query(
                "UPDATE scheduled_timer SET run_at = $2, slot_at = $2 \
                 WHERE owner = $1 AND name = 'r' AND status = 'scheduled'",
            )
            .bind(&owner)
            .bind(slot)
            .execute(&mut *tx)
            .await
            .unwrap();
            notify(&mut tx, &owner, slot).await;
            tx.commit().await.unwrap();
            slots.push(slot);
            // Exact, to the microsecond: a slot counted from the fire, which
            // is always a little after its own, would differ.
            assert_eq!(
                next_slot(&app.db, &owner, "r", slot).await,
                slot + hour,
                "the next slot on the schedule, neither skipped nor counted from the fire"
            );
        }
        stop(token, handle).await;

        assert_eq!(fired(&log), slots, "each slot fired once, in order");
        let fires = log.lock().unwrap().clone();
        assert!(
            fires.iter().all(|f| f.fired_at >= f.run_at),
            "none before it was due: {fires:?}"
        );
    });
}

/// Left alone, the loop wakes for each slot of a repeating timer in turn. A
/// stalled machine may make it skip a slot, as after an outage, so this checks
/// order and the grid; that no slot is skipped without a stall is in
/// `a_repeating_timer_keeps_its_cadence_and_fires_once_after_an_outage`.
#[test]
fn a_repeating_timer_fires_slot_after_slot() {
    common::run_test(async {
        let app = common::shared_app().await;
        let owner = owner();
        cleanup(&app.db, &owner);
        let log: Log = Arc::default();
        let timers = service(&app.db, &owner);
        timers.register_handler(&owner, "r", recorder(&log, 0));
        let first = at_secs(in_secs(1));
        let every = TimerRequest {
            repeat_secs: Some(2),
            ..request("r", first.timestamp())
        };
        timers.set(&owner, &every).await.unwrap();
        let (token, handle) = start(&timers);
        wait_for(&log, 3).await;
        stop(token, handle).await;

        let fires = log.lock().unwrap().clone();
        assert_eq!(fires[0].run_at, first, "the first slot first: {fires:?}");
        for f in &fires {
            assert_eq!(
                (f.run_at - first).num_microseconds().unwrap() % 2_000_000,
                0,
                "on the original grid, not counted from a fire time: {f:?}"
            );
            assert!(f.fired_at >= f.run_at, "fired before it was due: {f:?}");
        }
        for pair in fires.windows(2) {
            assert!(
                pair[1].run_at > pair[0].run_at,
                "each slot once, in order: {fires:?}"
            );
        }
    });
}

/// Each throttle refuses past its limit, with the limit named; nothing is
/// stored for a refused registration.
#[test]
fn each_throttle_refuses_past_its_limit() {
    common::run_test(async {
        let app = common::shared_app().await;
        let owner = owner();
        cleanup(&app.db, &owner);
        let timers = service(&app.db, &owner);
        timers.set_settings_override(Some(TimerSettings {
            max_concurrent: 1,
            max_per_plugin: 3,
            min_repeat_secs: 30,
            max_payload_bytes: 64,
        }));
        let later = in_secs(3600);

        // Payload.
        let big = TimerRequest {
            payload: serde_json::json!({ "text": "x".repeat(100) }),
            ..request("big", later)
        };
        let err = timers
            .set(&owner, &big)
            .await
            .expect_err("payload over 64 bytes");
        assert!(
            matches!(err, TimerRefused::PayloadTooLarge { max: 64, .. }),
            "{err:?}"
        );
        assert!(err.to_string().contains("64"), "{err}");

        // Repeat.
        let fast = TimerRequest {
            repeat_secs: Some(10),
            ..request("fast", later)
        };
        let err = timers
            .set(&owner, &fast)
            .await
            .expect_err("repeat under 30 s");
        assert!(
            matches!(err, TimerRefused::RepeatTooShort { min: 30 }),
            "{err:?}"
        );
        assert!(err.to_string().contains("30 seconds"), "{err}");

        // Per owner: three fit, the fourth is refused, and setting one of the
        // three again replaces it rather than counting twice.
        for name in ["a", "b", "c"] {
            timers.set(&owner, &request(name, later)).await.unwrap();
        }
        let err = timers
            .set(&owner, &request("d", later))
            .await
            .expect_err("a fourth timer");
        assert!(
            matches!(err, TimerRefused::TooMany { max: 3, .. }),
            "{err:?}"
        );
        timers
            .set(&owner, &request("a", later + 60))
            .await
            .expect("replacing one held is not a new timer");
        let held: i64 = sqlx::query_scalar("SELECT count(*) FROM scheduled_timer WHERE owner = $1")
            .bind(&owner)
            .fetch_one(&app.db)
            .await
            .unwrap();
        assert_eq!(held, 3, "nothing refused was stored");

        // Concurrency: with max_concurrent 1 the second due timer waits for
        // the first to finish.
        sqlx::query("DELETE FROM scheduled_timer WHERE owner = $1")
            .bind(&owner)
            .execute(&app.db)
            .await
            .unwrap();
        let running = Arc::new(AtomicUsize::new(0));
        let most = Arc::new(AtomicUsize::new(0));
        let done = Arc::new(AtomicUsize::new(0));
        let (r, m, d) = (running.clone(), most.clone(), done.clone());
        timers.register_handler(
            &owner,
            "slow",
            Arc::new(move |_t: FiredTimer| {
                let (r, m, d) = (r.clone(), m.clone(), d.clone());
                Box::pin(async move {
                    let now = r.fetch_add(1, Ordering::SeqCst) + 1;
                    m.fetch_max(now, Ordering::SeqCst);
                    tokio::time::sleep(Duration::from_millis(400)).await;
                    r.fetch_sub(1, Ordering::SeqCst);
                    d.fetch_add(1, Ordering::SeqCst);
                    Ok(())
                })
            }),
        );
        let now = Utc::now().timestamp();
        for i in 0..3 {
            timers
                .set(&owner, &request(&format!("slow:{i}"), now))
                .await
                .unwrap();
        }
        let (token, handle) = start(&timers);
        eventually("all three fired", || {
            ready((done.load(Ordering::SeqCst) == 3).then_some(()))
        })
        .await;
        stop(token, handle).await;
        assert_eq!(
            most.load(Ordering::SeqCst),
            1,
            "never more than one at once"
        );
    });
}

/// From the shutdown signal no timer starts; one already firing is waited
/// for and recorded.
#[test]
fn shutdown_starts_no_new_timer_and_waits_for_the_one_firing() {
    common::run_test(async {
        let app = common::shared_app().await;
        let owner = owner();
        cleanup(&app.db, &owner);
        let timers = service(&app.db, &owner);
        let log: Log = Arc::default();
        timers.register_handler(&owner, "later", recorder(&log, 0));
        // "long" says when it starts, then runs until the test lets it finish.
        let started = Arc::new(AtomicUsize::new(0));
        let finished = Arc::new(AtomicUsize::new(0));
        let gate = Arc::new(Semaphore::new(0));
        let (s, f, g) = (started.clone(), finished.clone(), gate.clone());
        timers.register_handler(
            &owner,
            "long",
            Arc::new(move |_t: FiredTimer| {
                let (s, f, g) = (s.clone(), f.clone(), g.clone());
                Box::pin(async move {
                    s.fetch_add(1, Ordering::SeqCst);
                    g.acquire().await.unwrap().forget();
                    f.fetch_add(1, Ordering::SeqCst);
                    Ok(())
                })
            }),
        );
        timers
            .set(&owner, &request("long", Utc::now().timestamp()))
            .await
            .unwrap();
        let (token, handle) = start(&timers);
        eventually("\"long\" is firing", || {
            ready((started.load(Ordering::SeqCst) == 1).then_some(()))
        })
        .await;
        token.cancel();
        // Due only once the signal is given, while "long" keeps the scheduler
        // from returning. The sleep is time for a wrong loop to start it; a
        // slow machine cannot make a right one do so.
        timers
            .set(&owner, &request("later", in_secs(-1)))
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert!(
            !handle.is_finished(),
            "the scheduler waits for the timer firing"
        );
        gate.add_permits(1);
        tokio::time::timeout(HANG, handle)
            .await
            .expect("stops once the timer firing is done")
            .unwrap();
        assert_eq!(
            finished.load(Ordering::SeqCst),
            1,
            "the one firing finished"
        );
        assert!(
            status(&app.db, &owner, "long").await.is_none(),
            "and its success was recorded"
        );
        assert!(
            log.lock().unwrap().is_empty(),
            "no timer starts after the signal"
        );
        let (status, attempts, _) = status(&app.db, &owner, "later").await.expect("still there");
        assert_eq!((status.as_str(), attempts), ("scheduled", 0));
    });
}

/// A handler that keeps failing is retried with backoff, then left `failed`
/// with its error.
#[test]
fn a_failing_handler_retries_then_lands_in_failed() {
    common::run_test(async {
        let app = common::shared_app().await;
        let owner = owner();
        cleanup(&app.db, &owner);
        let timers = service(&app.db, &owner);
        timers.set_retry_backoff(1, 1);
        let log: Log = Arc::default();
        let l = log.clone();
        timers.register_handler(
            &owner,
            "bad",
            Arc::new(move |t: FiredTimer| {
                let l = l.clone();
                Box::pin(async move {
                    l.lock().unwrap().push(Fire {
                        name: t.name,
                        run_at: t.run_at,
                        fired_at: t.fired_at,
                        by: 0,
                        attempt: t.attempt,
                    });
                    Err(format!("broken on attempt {}", t.attempt))
                })
            }),
        );
        timers
            .set(&owner, &request("bad", Utc::now().timestamp()))
            .await
            .unwrap();
        let (token, handle) = start(&timers);
        eventually("the timer is left failed", || async {
            let (status, _, _) = status(&app.db, &owner, "bad").await?;
            (status == "failed").then_some(())
        })
        .await;
        // Time for a wrong scheduler to try again: nothing more once it has
        // failed.
        tokio::time::sleep(Duration::from_secs(2)).await;
        stop(token, handle).await;

        let fires = log.lock().unwrap().clone();
        let attempts: Vec<i32> = fires.iter().map(|f| f.attempt).collect();
        assert_eq!(
            attempts,
            (1..=MAX_ATTEMPTS).collect::<Vec<_>>(),
            "{fires:?}"
        );
        for pair in fires.windows(2) {
            let gap = (pair[1].fired_at - pair[0].fired_at).num_milliseconds();
            assert!(
                gap >= 900,
                "retried after its backoff, not at once: {gap} ms"
            );
        }
        let (status, attempts, error) = status(&app.db, &owner, "bad").await.expect("kept");
        assert_eq!(status, "failed");
        assert_eq!(attempts, MAX_ATTEMPTS);
        assert_eq!(
            error.as_deref(),
            Some("broken on attempt 3"),
            "the error is kept"
        );
    });
}

/// A kernel timer this server has no handler for was set by a later release:
/// it is left for a server of that release, scheduled again with its attempt
/// not counted, never failed.
#[test]
fn a_kernel_timer_from_a_later_release_is_left_for_it() {
    common::run_test(async {
        let app = common::shared_app().await;
        let name = format!("b553_{}", Uuid::now_v7().simple());
        let pool = app.db.clone();
        let n = name.clone();
        common::defer_cleanup(move || async move {
            let _ = sqlx::query("DELETE FROM scheduled_timer WHERE owner = $1 AND name = $2")
                .bind(KERNEL_OWNER)
                .bind(n)
                .execute(&pool)
                .await;
        });
        let timers = service(&app.db, KERNEL_OWNER);
        timers
            .set(KERNEL_OWNER, &request(&name, Utc::now().timestamp()))
            .await
            .unwrap();
        let (token, handle) = start(&timers);
        let until = tokio::time::Instant::now() + Duration::from_secs(20);
        let mut left = None;
        while left.is_none() && tokio::time::Instant::now() < until {
            left = sqlx::query_as::<_, (String, i32)>(
                "SELECT status, attempts FROM scheduled_timer \
                 WHERE owner = $1 AND name = $2 AND last_fired_at IS NOT NULL \
                   AND status <> 'running'",
            )
            .bind(KERNEL_OWNER)
            .bind(&name)
            .fetch_optional(&app.db)
            .await
            .unwrap();
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        stop(token, handle).await;
        assert_eq!(left, Some(("scheduled".to_string(), 0)));
        let later: bool = sqlx::query_scalar(
            "SELECT run_at > now() FROM scheduled_timer WHERE owner = $1 AND name = $2",
        )
        .bind(KERNEL_OWNER)
        .bind(&name)
        .fetch_one(&app.db)
        .await
        .unwrap();
        assert!(later, "not claimed again at once");
    });
}

/// Registering a name again replaces it: one row, the new time and payload.
#[test]
fn registering_the_same_name_again_replaces_the_timer() {
    common::run_test(async {
        let app = common::shared_app().await;
        let owner = owner();
        cleanup(&app.db, &owner);
        let timers = service(&app.db, &owner);
        timers
            .set(&owner, &request("same", in_secs(100)))
            .await
            .unwrap();
        let replaced = TimerRequest {
            payload: serde_json::json!({ "v": 2 }),
            ..request("same", in_secs(200))
        };
        let t = timers.set(&owner, &replaced).await.unwrap();
        let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM scheduled_timer WHERE owner = $1")
            .bind(&owner)
            .fetch_one(&app.db)
            .await
            .unwrap();
        assert_eq!(rows, 1);
        assert_eq!(t.run_at.timestamp(), replaced.run_at);
        assert_eq!(t.payload, serde_json::json!({ "v": 2 }));
    });
}

/// Shutdown that lands while the loop is claiming starts no handler, and
/// gives the claim back: the timer is scheduled again, its attempt not
/// counted, for the next server to fire.
#[test]
fn shutdown_during_a_claim_starts_nothing_and_gives_the_claim_back() {
    common::run_test(async {
        let app = common::shared_app().await;
        let owner = owner();
        cleanup(&app.db, &owner);
        let log: Log = Arc::default();
        let timers = service(&app.db, &owner);
        timers.register_handler(&owner, "due", recorder(&log, 0));
        timers
            .set(&owner, &request("due", in_secs(-1)))
            .await
            .unwrap();

        let token = CancellationToken::new();
        let on_claim = token.clone();
        timers.set_before_claim_hook(Some(Arc::new(move || on_claim.cancel())));
        let handle = tokio::spawn(timers.clone().run_scheduler(token.clone()));
        tokio::time::timeout(HANG, handle)
            .await
            .expect("the scheduler stops")
            .expect("the scheduler did not panic");
        tokio::time::sleep(Duration::from_millis(200)).await;

        assert!(
            log.lock().unwrap().is_empty(),
            "no handler started after shutdown"
        );
        let (status, attempts, claimed): (String, i32, Option<Uuid>) = sqlx::query_as(
            "SELECT status, attempts, claim_token FROM scheduled_timer WHERE owner = $1 AND name = 'due'",
        )
        .bind(&owner)
        .fetch_one(&app.db)
        .await
        .unwrap();
        assert_eq!(
            status, "scheduled",
            "given back, not left running until its lease"
        );
        assert_eq!(attempts, 0, "the attempt that never ran is not counted");
        assert_eq!(claimed, None);
    });
}

/// A timer set on this server, through the plugin host interface, wakes this
/// server's sleeping loop even with no `LISTEN` connection.
#[test]
fn a_plugin_timer_set_here_wakes_this_servers_loop_without_listen() {
    common::run_test(async {
        let app = common::shared_app().await;
        let owner = owner();
        cleanup(&app.db, &owner);
        let log: Log = Arc::default();
        let timers = service(&app.db, &owner);
        timers.set_listen(false);
        timers.register_handler(&owner, "w", recorder(&log, 0));
        timers
            .set(&owner, &request("w:far", in_secs(3600)))
            .await
            .unwrap();
        let (token, handle) = start(&timers);
        long_asleep(&timers).await;

        let at = in_secs(2);
        let code = trovato_kernel::host::timer::set_for(
            &app.db,
            &owner,
            &serde_json::json!({ "name": "w:near", "run_at": at }).to_string(),
        )
        .await;
        assert_eq!(code, 0, "set");
        wait_for(&log, 1).await;
        stop(token, handle).await;

        let fires = log.lock().unwrap().clone();
        assert_eq!(fires.len(), 1, "{fires:?}");
        assert_eq!(fires[0].run_at, at_secs(at));
        assert!(
            fires[0].fired_at >= fires[0].run_at,
            "fired before it was due: {fires:?}"
        );
    });
}

/// Lowering the concurrency throttle takes effect while a backlog keeps
/// timers due without a break, not only once it clears.
#[test]
fn a_lowered_concurrency_applies_during_a_backlog() {
    common::run_test(async {
        let app = common::shared_app().await;
        let owner = owner();
        cleanup(&app.db, &owner);
        let timers = service(&app.db, &owner);
        timers.set_settings_override(Some(TimerSettings {
            max_concurrent: 4,
            ..test_settings()
        }));
        let active = Arc::new(AtomicUsize::new(0));
        // How many were running with each start, itself included, in order.
        // Every one then runs until the test lets one finish.
        let starts: Arc<Mutex<Vec<usize>>> = Arc::default();
        let gate = Arc::new(Semaphore::new(0));
        {
            let (active, starts, gate) = (active.clone(), starts.clone(), gate.clone());
            timers.register_handler(
                &owner,
                "b",
                Arc::new(move |_t: FiredTimer| {
                    let (active, starts, gate) = (active.clone(), starts.clone(), gate.clone());
                    Box::pin(async move {
                        let now = active.fetch_add(1, Ordering::SeqCst) + 1;
                        starts.lock().unwrap().push(now);
                        gate.acquire().await.unwrap().forget();
                        active.fetch_sub(1, Ordering::SeqCst);
                        Ok(())
                    })
                }),
            );
        }
        for i in 0..12 {
            timers
                .set(&owner, &request(&format!("b:{i:02}"), in_secs(-1)))
                .await
                .unwrap();
        }
        let started = |n: usize| {
            let starts = starts.clone();
            async move {
                eventually(&format!("{n} timers started"), || {
                    ready((starts.lock().unwrap().len() >= n).then_some(()))
                })
                .await;
            }
        };
        let (token, handle) = start(&timers);
        started(4).await;
        timers.set_settings_override(Some(TimerSettings {
            max_concurrent: 1,
            ..test_settings()
        }));
        // The loop rereads the throttle once its copy is a second old. With all
        // four places held it can start nothing meanwhile, so a longer wait
        // than this changes nothing.
        tokio::time::sleep(Duration::from_millis(1500)).await;
        // One finishes at a time, and the rest of the backlog stays due. The
        // first start after the change needs all four places empty.
        gate.add_permits(4);
        for n in 5..=12 {
            started(n).await;
            gate.add_permits(1);
        }
        stop(token, handle).await;

        let starts = starts.lock().unwrap().clone();
        assert_eq!(starts.len(), 12, "every timer fired once: {starts:?}");
        assert!(
            starts[..4].contains(&4),
            "four at once before the change: {starts:?}"
        );
        assert!(
            starts[4..].iter().all(|running| *running == 1),
            "one at a time once lowered: {starts:?}"
        );
    });
}

/// Running a repeating timer now, before its first slot, does not move its
/// schedule earlier: the next run is still that first slot.
#[test]
fn running_a_repeating_timer_early_keeps_its_first_slot() {
    common::run_test(async {
        let app = common::shared_app().await;
        let owner = owner();
        cleanup(&app.db, &owner);
        let log: Log = Arc::default();
        let timers = service(&app.db, &owner);
        timers.register_handler(&owner, "daily", recorder(&log, 0));
        let first = in_secs(10 * 86_400);
        let set = timers
            .set(
                &owner,
                &TimerRequest {
                    repeat_secs: Some(86_400),
                    ..request("daily", first)
                },
            )
            .await
            .unwrap();
        timers
            .admin_change(set.id, &trovato_kernel::timer::AdminChange::RunNow)
            .await
            .unwrap();
        let (token, handle) = start(&timers);
        wait_for(&log, 1).await;
        // Stopping waits for the run to be recorded.
        stop(token, handle).await;

        assert_eq!(log.lock().unwrap().len(), 1, "ran now");
        let next: DateTime<Utc> =
            sqlx::query_scalar("SELECT run_at FROM scheduled_timer WHERE id = $1")
                .bind(set.id)
                .fetch_one(&app.db)
                .await
                .unwrap();
        assert_eq!(
            next.timestamp(),
            first,
            "the next run is the first slot, not a day from now"
        );
    });
}

/// An owner over a limit lowered below what it holds can still replace the
/// timers it has; only a new name is refused.
#[test]
fn an_owner_over_a_lowered_limit_can_still_replace_its_timers() {
    common::run_test(async {
        let app = common::shared_app().await;
        let owner = owner();
        cleanup(&app.db, &owner);
        let timers = service(&app.db, &owner);
        for name in ["a", "b", "c"] {
            timers
                .set(&owner, &request(name, in_secs(3600)))
                .await
                .unwrap();
        }
        timers.set_settings_override(Some(TimerSettings {
            max_per_plugin: 2,
            ..test_settings()
        }));

        let later = in_secs(7200);
        let moved = timers.set(&owner, &request("b", later)).await;
        assert_eq!(
            moved
                .expect("replacing a held timer adds none")
                .run_at
                .timestamp(),
            later
        );
        let new = timers.set(&owner, &request("d", in_secs(3600))).await;
        assert!(
            matches!(new, Err(TimerRefused::TooMany { max: 2, .. })),
            "a new name is refused: {new:?}"
        );
    });
}

/// The payload limit cannot be raised past what a plugin can read back: a
/// larger payload is refused whatever the throttle says.
#[test]
fn the_payload_limit_has_a_ceiling() {
    common::run_test(async {
        let app = common::shared_app().await;
        let owner = owner();
        cleanup(&app.db, &owner);
        let timers = service(&app.db, &owner);
        timers.set_settings_override(Some(TimerSettings {
            max_payload_bytes: 1_000_000,
            ..test_settings()
        }));
        let big = TimerRequest {
            payload: serde_json::json!({ "blob": "x".repeat(70_000) }),
            ..request("big", in_secs(3600))
        };
        let refused = timers.set(&owner, &big).await;
        assert!(
            matches!(
                refused,
                Err(TimerRefused::PayloadTooLarge {
                    max: trovato_kernel::timer::MAX_PAYLOAD_LIMIT,
                    ..
                })
            ),
            "{refused:?}"
        );
    });
}
