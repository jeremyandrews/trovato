The `zz_operator_cli_test` target was at its CI time budget: 666.6 s over both
passes on main against a budget of 673.6 s, so any slower runner turned an
unrelated pull request red.

Sixteen of its tests held one mutex for their whole body, because cache
generation counters and the shared search settings copy live in the one Redis
every test shares, and each test's reported time included its wait for the
others. Each of those tests now takes a Redis logical database of its own
(databases 6 to 10, which no test-all.sh lane or other test uses, claimed with a `SET NX` key so two never share one, in one
process or many), which isolates the counters and the settings copy because the
kernel does not use Redis pub/sub; the mutex and the matching nextest group are
gone. A new test proves a cache clear in one test never reaches another test's
running server. The tests also copy one migrated template database per process
instead of creating and migrating a database each.

Measured times are in `docs/design/ci-flakes-2026-12/b575d-before.md` and
`b575d-after.md`.
