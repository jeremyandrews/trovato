Four kernel unit tests that assert on a log line no longer lose it when
other tests run beside them.

The comment thread test (`a_failed_thread_is_logged_at_error_once_with_the_template_and_message`)
failed in about one full `cargo test --lib` run in ten on the Mac Studio, and
`repeated_unreadable_comment_answers_warn_once` less often, both with nothing
captured, and both passed alone. Each captured logs with a subscriber scoped
to its own thread. `tracing` caches whether a callsite is wanted the first
time any thread reaches it, and while a thread scoped subscriber is the only
live one, it asks the reaching thread's default: on another test thread that
is no subscriber, so the callsite was cached as never wanted and the
capturing test's event was dropped. Production installs one global
subscriber at start, so the server never loses a line this way.

Tests now capture through `test_log::capture_logs`, one subscriber installed
process wide before `main` (so before any test thread can reach a callsite),
which answers every callsite with "sometimes" and decides
per event whether the emitting thread is capturing. The two comment tests,
`an_unknown_decision_from_a_newer_plugin_counts_as_allow` and
`queue_worker_logs_kernel_diagnostics_at_error_level` use it with their
assertions unchanged, and a forcing test reproduces the lost line in a child
process with the old capture. The cause and the before and after runs are in
`docs/design/ci-flakes-2026-12/b575c-causes.md`.
