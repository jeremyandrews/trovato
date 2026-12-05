An agent testing a change had two bad choices: `cargo test --all`, which runs
about 340 integration test binaries one after another (each already built and
linked against the whole kernel, which is where nearly half of a rebuild goes),
or guessing which of them to run. `config_storage_test` also built a full
25 connection `TestApp` per test, so a thread count above CI's pinned four asked
Postgres for more connections than it allows and failed with pool timeouts.

`scripts/test-changed.sh` now runs only the unit tests of the crates a change
touches and the integration targets it selects, and `scripts/test-all.sh` runs
every test with the integration binaries in parallel lanes, each with its own
database and Redis index, partitioned by the CI shard partition. A directly
built test `TestApp` now defaults to a pool of 5 connections and the shared
one keeps 25, and `config_storage_test` uses the shared app like the rest of
the suite. `scripts/build-test-plugins.sh` builds the WASM fixture plugins once
per checkout. A compilation cache for the plugin modules was measured and not
kept: it saved nothing a run could see. The numbers are in
`docs/performance/test-suite.md`.
