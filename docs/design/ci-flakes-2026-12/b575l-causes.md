# B575l causes: moderation_workflows_test

Two costs make up the target's time.

1. **The shared app start, about 6 s.** The first test to call `shared_app()`
   builds the whole `TestApp`. Every integration target pays it once and it is
   shared kernel fixture code, so it is not changed here.
2. **A 4.7 s test that held the file's `SITE_WIDE` lock.**
   `config_export_then_import_into_a_clean_database_keeps_the_workflow_and_assignment`
   creates two scratch databases and runs the full migrations in each (about
   2.3 s apiece). It touches nothing in the shared database (its `app` was
   bound and then dropped with `let _ = app;`), yet it took `site_wide()`.
   `SITE_WIDE` exists so that a `config import` against the shared database
   never reads another test's half committed state; a test confined to its own
   scratch databases has no such window. Because it held the mutex, the 13 other
   tests that take it queued behind the 4.7 s, and the app start came
   first as well: the target's time was start + 4.7 + the rest, serial, about
   12.5 s.

There are no sleeps, polling or timers in the file.
