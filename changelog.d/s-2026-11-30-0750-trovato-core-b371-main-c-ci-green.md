`main`'s CI is green again, and a pull request now runs every job that can turn
it red (B371). Each root cause below names the commit that introduced it.

The Coverage job failed on every push to `main` from 3996973c (BG16) on,
unseen, because it ran only after a merge. It built and linked every
instrumented integration test binary on one runner. Each is about 450 MB, and
there are now 272 of them, so the runner's disk ran out with about 122 GB
needed against 105 GB free. MinIO, which BG16 added to the job, was the first
thing to refuse a write. Coverage now runs on every pull request, in four
shards that use the Test job's partition (`scripts/ci-test-shard.sh` takes the
cargo command from `CARGO_TEST`), and each shard uploads its own report.

The Cluster job failed once on 0768915 because Postgres could not bind host
port 56432, which an outgoing connection already held. The harness has used
that port since ee509112 (B95), and it sits inside Linux's ephemeral range
(32768 to 60999). It is now 25432. `scripts/ci-check-host-ports.sh` refuses a
compose host port in that range, and the CI script tests run it.

Test shards were cancelled at their 30 minute limit six times. Five of them
started cold: the repository's 10 GB of Actions cache held 10.07 GB of
`main`'s own caches, so every pull request that saved a cache evicted one of
`main`'s. Every Rust cache is now saved from `main` only, and the Pagefind
Harness and Rollback jobs keep only the cargo registry. The sixth was warm: a
shard had grown to 24 minutes with no single commit to blame, since 90 test
files had arrived since 076c72c0 (B212) set the budget at 20. The Test job now
has a fourth shard, and the shard weights are refreshed from a current run, so
a shard plans 980 s where it planned 1300.

Switching the default theme twice in quick succession could leave the earlier
theme showing on the server that saved it, until its next cache poll. A reload
triggered by a theme cache bump read the stored choice, lost the race to the
save, and then applied the stale choice over it. That has been possible since
c41982ea (B108). The engine now holds one lock while it reads and applies the
stored choice, and while it stores and applies a new one.
`a_reload_racing_a_save_never_undoes_it` holds a reload between its two reads
and fails without the lock.

`client_ip_storage_test`'s CLIENT_IP_STORAGE=none test failed about once in
sixty second passes. It searched the whole database for its random
`198.18.N.` network, out of 250, and sometimes found an address that the
`full` or `truncated` test had stored in the same network. That has been
possible since 2886cd26 (B121). The two tests that search now draw from ranges
that no storing test uses, and a unit test checks the ranges stay disjoint.

`gather_tile_test`'s one row against six rows query count failed as 18 against
17 when another test's writes cleared a cache between the warm-up and the
counted request. The test came in with 62cfe450 (B74.3), and 076c72c0 (B212)
let the tests in a binary run at once. The counting test now holds the file's
lock for writing, and the other tests in the file hold it for reading.

Every test command in the Test, Coverage and Cluster jobs now passes
`--no-fail-fast`, so one run shows every red test.
