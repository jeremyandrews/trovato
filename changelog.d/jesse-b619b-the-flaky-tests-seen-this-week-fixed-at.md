Eight tests that failed this week in changes that did not touch them are
fixed at their causes. A `MIGRATE_ON_START=false` server waiting for its
schema now logs the address it bound (`bound=`), as "Server listening" already
did, so a supervisor that starts it with `PORT=0` can reach its probes before
the schema is ready; and `not_found_log::clear_resolved_among` applies the
404 log's clear rule to given paths only.

- `timer_test`: the wake test asserted the fire came within 1000 ms of its
  due time, which a loaded runner overshoots; it now waits until the loop is
  asleep (`TimerService::sleeping_until`), writes the timer as another server
  would, the row and its `NOTIFY` with no in-process wake, and asserts the
  fire was claimed no earlier than it was due and before that sleep would
  have ended, which is what tells a wake from a recheck.
- `cron_key_test`: the log capture is a subscriber scoped to one request, and
  another test reaching the same refusal on another thread cached the
  callsite as never enabled; each test now first installs, once for the
  target, a process default that leaves every callsite to be decided per
  event.
- `zero_downtime_test`: servers were given a port the test had bound and
  released, which another process could take first ("Address already in
  use"); they now bind `PORT=0` and the test reads the port they logged.
- `gather_relationship_plan_test`: two migrated indexes have the
  `(author_id, created DESC, id DESC)` key, and the planner picks either on
  cost; the test asserts the follow feed reads `item` through an index of
  that shape rather than naming the planner's pick, and, with the older index
  dropped in a rolled back transaction on its own seed, through the content
  only one, whose `kind = 0` predicate it also checks.
- `not_found_log_test`: the clear resolved tests swept the whole log, removing
  the entries the other was about to count; they clear only their own paths
  and count exactly one. Concurrent settings saves could read back another
  process’s restored defaults. A database lock now covers the save through cleanup.
  Other paths could crowd the report fixtures off page one. Both now rank
  above existing entries while keeping their original hit-count difference.
- `zz_operator_cli_test`: its HTTP client relied on another test having
  installed the TLS provider; it installs it itself.
- `integration_test`: the pathauto tests restored `pathauto_patterns` and
  removed their rows only when they passed, and the first used a fixed alias;
  one fixture now gives each a type and alias of its own (random, not a
  UUIDv7 prefix, which repeats for a minute), removes its rows by id and
  restores the setting pass or fail, and fails the test when the setting
  cannot be read or put back. `e2e_admin_plugin_list_shows_plugins` counted
  on another test's `plugin_status` rows (the shared app discovers no plugin
  on disk); it lists one of its own. Its registration and pathauto locks already
  held across processes.
- `language_navigation_test`: items, aliases, translations, menu links and
  gathers were removed only when a test passed; each is now removed when the
  test ends, pass or fail, by its own id, with its cleanup registered before
  the first row is written.
