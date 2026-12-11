//! Capturing what a unit test logs through `tracing`.
//!
//! A test that asserts on a log line calls [`capture_logs`] and reads back the
//! text the `fmt` layer wrote for the events its own thread emitted.

use tracing::Level;

/// Runs `f` and returns its result with what it logged at `level` or more
/// severe, formatted by `tracing_subscriber::fmt` without colour.
pub(crate) fn capture_logs<R>(level: Level, f: impl FnOnce() -> R) -> (R, String) {
    #[derive(Clone, Default)]
    struct Captured(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);
    impl std::io::Write for Captured {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .extend_from_slice(bytes);
            Ok(bytes.len())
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

    let captured = Captured::default();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(captured.clone())
        .with_ansi(false)
        .with_max_level(level)
        .finish();
    let result = tracing::subscriber::with_default(subscriber, f);
    let bytes = captured
        .0
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    (result, String::from_utf8_lossy(&bytes).into_owned())
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    /// Set in the child process [`a_callsite_first_reached_on_another_thread_is_captured`]
    /// starts, so the child runs the scenario instead of starting another.
    const CHILD: &str = "TROVATO_TEST_LOG_FORCING_CHILD";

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
        if std::env::var_os(CHILD).is_some() {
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
            return;
        }

        let module = module_path!()
            .split_once("::")
            .map(|(_, rest)| rest)
            .unwrap();
        let name = format!("{module}::a_callsite_first_reached_on_another_thread_is_captured");
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([name.as_str(), "--exact", "--nocapture", "--test-threads=1"])
            .env(CHILD, "1")
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            output.status.success() && stdout.contains("1 passed"),
            "the forced interleaving lost the event:\n{stdout}\n{stderr}"
        );
    }
}
