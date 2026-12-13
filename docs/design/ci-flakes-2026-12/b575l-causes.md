# B575l causes: moderation_workflows_test

The "Test time budgets" job does not compare the target's wall time. It adds
each test's own libtest time (`--report-time`) over a pass, doubles the faster
pass and divides by the runner's calibration. A test is charged the time it
spends waiting on a lock, so a long test that holds a lock inflates the time
of every test queued behind it.

Two costs make up the target's time.

1. **The shared app start, about 6 s.** The first test to call `shared_app()`
   builds the whole `TestApp`. Every integration target pays it once and it is
   shared kernel fixture code, so it is not changed here. Tests that reach
   `site_wide()` first queue behind it too.
2. **A 4.7 s test that held the file's `SITE_WIDE` lock.**
   `config_export_then_import_into_a_clean_database_keeps_the_workflow_and_assignment`
   creates two scratch databases and runs the full migrations in each (about
   2.3 s apiece). It touches nothing in the shared database (its `app` was
   bound and then dropped with `let _ = app;`), yet it took `site_wide()`.
   `SITE_WIDE` exists so that a `config import` against the shared database
   never reads another test's half committed state; a test confined to its own
   scratch databases has no such window. While it held the mutex, any of the
   19 tests that still take it and were scheduled in that window waited, and
   each was charged the wait. Which tests those are depends on libtest's
   order and the thread count (four in CI), so the waiter count varies from
   run to run; it is not a fixed number.

There are no sleeps, polling or timers in the file.
