The causes of `main`'s failed CI runs from 2026-11-28 to 2026-11-30 are fixed,
and a pull request now runs every job that can turn `main` red (B371). Each
root cause below names the commit that introduced it.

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

Enabling the redirects plugin on a running server did nothing until a restart,
and disabling it did not stop redirects. The kernel made its redirect cache
only when `trovato_redirects` was enabled at startup, which has been the case
since 2ff3a621 (0.99.0), and the redirect middleware served from whatever
cache existed. The cache is now always made,
and it is handed out only while the plugin is enabled.
`redirect_plugin_toggle_test` turns the plugin off, on and off again on one
running app. `import_test`'s redirect test, which failed on a fresh database
for this reason, passes there now.

Two more test targets failed once the fourth shard changed which targets share
a database. `edge_cache_test` (423b32e9, B303) left a promoted item and a
sidebar tile behind, and `admin_i18n_test` then found their text on every
front-end page. Both are now deleted when the test ends, the fix that also
reached `main` in #402.
`admin_lists_test`'s pipeline forms test (84fc7e2a, B83c) opened the comment
listing without enabling the comments plugin, which owns that route. It worked
only because a target that ran earlier in the same database had enabled the
plugin. It now enables the plugin itself.

`admin_search_test` (8a1a7338, B199) failed on a fresh database. Its search
test reads a plugin's row off `/admin/plugins`, and the test app lists only
the plugins its database knows, which on a fresh database is none. It passed
only after an earlier target in the same database had installed one. Every
test in the file now enables the comments plugin before its first request.

A site with two languages and the content translation plugin off answered
500 on every gather page outside the default language, and its menus there
came back empty. The kernel read `item_translation`, a table that belongs to
that plugin, whether or not the plugin was on: the gather's translation
overlay since 2ff3a621 (0.99.0), and the menu labels' lookup since 0c0f5a2c
(B74.2). `language_navigation_test`'s gather menu test, added in 81459e78
(B187c), requested such a page, and passed only when another test or target
had already created the table. Both reads now happen only while the plugin is
enabled. `with_content_translation_off_nothing_is_translated` renders the
same gather page with the plugin off and on, and fails without the change.

A plugin queue of width one could run its whole backlog at once. The claim,
there since 2ff3a621 (0.99.0), was `UPDATE ... WHERE id IN (SELECT ... LIMIT n
FOR UPDATE SKIP LOCKED)`. On a table whose statistics say it is nearly empty,
Postgres plans that as a nested loop that reruns the subquery for every row.
Each rerun skips the row the statement has just claimed, so `LIMIT 1` yields
the next one, and one claim took every ready row. This is why
`plugin_queue_v2_test`'s drain budget test failed now and then, always in a
second pass over the same database, with two or four jobs dead instead of
one, or none left. The rows are now picked once, in a CTE.
`a_claim_of_one_takes_one_row_on_a_table_analyzed_empty` analyzes the table
empty and claims one of eight rows; the old statement claims all eight.
