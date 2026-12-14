# B575d: `zz_operator_cli_test` after

What changed:

- The tests that took `CLEARING` take an `IsolatedRedis` instead: a Redis
  logical database (6 to 10) claimed with `SET NX` in database 0, emptied when
  taken and given back. The kernel does not use Redis pub/sub (cache
  invalidation is the polled `cache:gen` hash and its stream), so a logical
  database isolates the counters, the stream and the cached search settings.
  `REDIS_URL` with a database path is already supported by the kernel, the
  session layer and the cron service. No kernel change was needed, so no
  cache key namespace was added.
- `migrated()` copies one migrated template per test process
  (`ScratchDb::keep_as_template`, `create_from_template`).
- `a_bump_in_one_test_never_reaches_another_tests_server` runs a `cache clear`
  in one test's Redis while another test's server holds a cached item. With
  `B575D_SHARED_REDIS=1` both use database 0 and it is the old behaviour.
- The `cli-cache-clear` nextest group is removed.

Under nextest each test is its own process, so each builds its own template
(one migration, plus a copy) and the template databases are cleared by the next
run's `drop_stale`, as `field_index_test`'s are.

Measured times: to be read from the head commit's CI timing artifacts.

Claim hygiene: a claim that cannot empty its database fails the test; only the
owner of a still valid claim empties the database or deletes the claim on
release; acquisition waits at most two minutes. Databases 6 to 10 are kept for
this target (`test-all.sh` allows at most 5 lanes, databases 11 to 15 belong to
other tests that empty them).

The `@target` line in `.config/slow-tests.txt` is lowered from the head CI
run's measurement, which a later commit on this branch records here; it was
not measurable where this change was written.
