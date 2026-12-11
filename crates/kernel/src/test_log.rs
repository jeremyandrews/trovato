//! Capturing what a unit test logs through `tracing`.
//!
//! A test that asserts on a log line calls [`capture_logs`] and reads back the
//! text the `fmt` layer wrote for the events its own thread emitted.
//!
//! The capture is one subscriber installed as the process wide default before
//! `main` runs, not a subscriber scoped to the test's thread with
//! `tracing::subscriber::with_default`. `tracing` caches each callsite's
//! interest process wide, and while a thread scoped subscriber is the only
//! live one, a callsite first reached on another thread (one with no
//! subscriber of its own, as most test threads are) is cached as never
//! enabled, which hid the event from the capturing test. The global capture
//! answers every callsite with "sometimes", so no callsite can be cached as
//! never, and decides per event, on the emitting thread, whether that thread
//! is capturing. It is installed before `main` because installing it later,
//! on the first capture, leaves a window: a thread that began registering a
//! callsite before then can store its `never` after the installation's
//! rebuild. The integration tests remove the same cause the same way, with a
//! global `NoSubscriber` (`kernel-test-common`'s
//! `scoped_subscribers_see_every_callsite`); the unit tests need a global
//! subscriber that also captures.

use std::cell::RefCell;

use tracing::{Level, Metadata, Subscriber, subscriber::Interest};
use tracing_subscriber::layer::{Context, Layer, SubscriberExt};

thread_local! {
    /// The level this thread captures at and what it has captured, while it
    /// is inside [`capture_logs`].
    static CAPTURE: RefCell<Option<(Level, Vec<u8>)>> = const { RefCell::new(None) };
}

/// Lets an event through only on a thread inside [`capture_logs`], at or above
/// the level it captures at.
struct ThreadGate;

impl<S: Subscriber> Layer<S> for ThreadGate {
    fn register_callsite(&self, _metadata: &'static Metadata<'static>) -> Interest {
        // Whether a callsite is wanted depends on the thread reaching it, so
        // it is never cached as always or never.
        Interest::sometimes()
    }

    fn enabled(&self, metadata: &Metadata<'_>, _ctx: Context<'_, S>) -> bool {
        CAPTURE.with(|capture| {
            capture
                .borrow()
                .as_ref()
                .is_some_and(|(level, _)| metadata.level() <= level)
        })
    }
}

/// Writes into the current thread's capture.
struct ThreadWriter;

impl std::io::Write for ThreadWriter {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        CAPTURE.with(|capture| {
            if let Some((_, captured)) = capture.borrow_mut().as_mut() {
                captured.extend_from_slice(bytes);
            }
        });
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Installs the capturing subscriber as the process default, before `main`
/// and so before any test thread exists.
///
/// # Panics
///
/// If another subscriber was installed as the process default first, which
/// nothing does before `main`.
// Test support only (the module is `#[cfg(test)]`): a second process wide
// subscriber is a broken test binary, and failing loudly is what a test wants.
#[allow(clippy::expect_used)]
// SAFETY: runs before `main`, where only what needs no runtime set up by
// `main` is sound. Building the subscriber allocates and
// `set_global_default` takes a lock and stores atomics; neither uses threads,
// thread locals, I/O or anything else `main` initialises.
#[ctor::ctor(unsafe)]
fn install() {
    let subscriber = tracing_subscriber::registry()
        .with(
            tracing_subscriber::fmt::layer()
                .with_ansi(false)
                .with_writer(|| ThreadWriter),
        )
        .with(ThreadGate);
    tracing::subscriber::set_global_default(subscriber)
        .expect("nothing installs a process wide subscriber before main");
}

/// Runs `f` and returns its result with what it logged at `level` or more
/// severe, formatted by `tracing_subscriber::fmt` without colour.
///
/// Only events emitted on the calling thread are captured. The thread must
/// not have a subscriber of its own set with `with_default` or `set_default`,
/// which would take the events instead.
///
/// # Panics
///
/// If called inside another `capture_logs` on the same thread.
pub(crate) fn capture_logs<R>(level: Level, f: impl FnOnce() -> R) -> (R, String) {
    CAPTURE.with(|capture| {
        let mut capture = capture.borrow_mut();
        assert!(capture.is_none(), "capture_logs does not nest");
        *capture = Some((level, Vec::new()));
    });
    // Taken back out even if `f` panics, so the thread's next test starts clean.
    struct Finish;
    impl Drop for Finish {
        fn drop(&mut self) {
            CAPTURE.with(|capture| capture.borrow_mut().take());
        }
    }
    let finish = Finish;
    let result = f();
    let captured = CAPTURE.with(|capture| {
        capture
            .borrow_mut()
            .take()
            .map(|(_, captured)| captured)
            .unwrap_or_default()
    });
    drop(finish);
    (result, String::from_utf8_lossy(&captured).into_owned())
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    /// Set in the child process [`run_alone`] starts, so the test it names runs
    /// its scenario instead of starting another child.
    const CHILD: &str = "TROVATO_TEST_LOG_CHILD";

    /// Whether this process is the child [`run_alone`] started.
    fn in_child() -> bool {
        std::env::var_os(CHILD).is_some()
    }

    /// Runs the test `name` (in this module) alone in a new process of this
    /// test binary, so no other test has touched `tracing`'s process wide
    /// state, and asserts it passed.
    fn run_alone(name: &str) {
        let module = module_path!()
            .split_once("::")
            .map(|(_, rest)| rest)
            .unwrap();
        let name = format!("{module}::{name}");
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([name.as_str(), "--exact", "--nocapture", "--test-threads=1"])
            .env(CHILD, "1")
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            output.status.success() && stdout.contains("1 passed"),
            "{name} failed when run alone:\n{stdout}\n{stderr}"
        );
    }

    /// One `error!` callsite, reached from two threads.
    fn reach_the_callsite(who: &str) {
        tracing::error!(who, "the b575c forcing callsite");
    }

    /// The interleaving that lost the comment thread's log line, forced.
    ///
    /// `tracing` caches each callsite's interest process wide when the
    /// callsite is first reached. If the only live dispatcher is the one a
    /// test captures with, and another thread with no subscriber of its own
    /// reaches the callsite first, the cache is computed from that thread's
    /// default and the capturing thread's event is never seen. Other tests
    /// make that happen by chance; this test makes it happen every time, in a
    /// process of its own so no other test's dispatcher is alive.
    #[test]
    fn a_callsite_first_reached_on_another_thread_is_captured() {
        if !in_child() {
            run_alone("a_callsite_first_reached_on_another_thread_is_captured");
            return;
        }
        let ((), log) = capture_logs(Level::TRACE, || {
            std::thread::spawn(|| reach_the_callsite("elsewhere"))
                .join()
                .expect("the other thread does not panic");
            reach_the_callsite("capturing");
        });
        assert!(
            log.lines().any(|l| l.contains("ERROR")
                && l.contains("the b575c forcing callsite")
                && l.contains("capturing")),
            "the capturing thread's event is captured, log was:\n{log}"
        );
        assert!(
            !log.contains("elsewhere"),
            "another thread's event is not, log was:\n{log}"
        );
    }

    /// The capturing subscriber is the process default before any test runs.
    ///
    /// Installed lazily, by the first capture, it would leave a window: a
    /// thread that began registering a callsite before the installation
    /// computes `never` from its own empty default and can store it after the
    /// installation's rebuild of every callsite, so a capture of that callsite
    /// would still lose its event. Installed before `main`, no thread can have
    /// reached a callsite yet. Run alone, so no other test can have captured
    /// (and installed it) first.
    #[test]
    fn the_capture_is_installed_before_any_test_runs() {
        if !in_child() {
            run_alone("the_capture_is_installed_before_any_test_runs");
            return;
        }
        assert!(
            tracing::dispatcher::has_been_set(),
            "no process wide subscriber before the first capture"
        );
    }
}
