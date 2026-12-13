# B575k: the pgvector gated tests

## The failure

`semantic_plugin_test::ranked_ids_stay_access_checked` failed on every
database with pgvector (the Mac Studio's, and a fresh `pgvector/pgvector:pg16`
container), and passed in CI only because CI's `postgres:16` has no pgvector
and the test returned early.

Reproduced on a fresh `pgvector/pgvector:pg16` database at `origin/main`
`31b8dc783`:

```
test ranked_ids_stay_access_checked ... FAILED
thread 'ranked_ids_stay_access_checked' panicked at crates/kernel/tests/semantic_plugin_test.rs:332:9:
[]
```

Line 332 is `assert!(anonymous.contains(&public.to_string()))`: the anonymous
gather listed nothing, not even the published item. The plugin ranked both
items correctly (the assertion before it passed).

## The cause

A test bug, not an access leak. The gather ran with `QueryContext::default()`,
whose `viewer` is `None`; `execute_definition` turns that into
`UserContext::anonymous()`, which holds no permission at all. Viewing any
item needs `access content` (`ItemService::check_access`), which the anonymous
role on a real site holds (`role_permissions` on a fresh install: `access
content`, `search content`, `use ai`) and which routes load into the
visitor's context. So the test's "visitor" could see nothing, published or
not, and the test could never pass; it has failed this way since it was
written (B359d), where no CI job ever ran it.

Proof, with debug output added for the diagnosis and then removed: on the same
data an administrator listed both items, a gather of every `conference` with
no filter at all listed nothing (`(0, [])`) for `QueryContext::default()`,
and the `In` filter gather counted 0. The `In` filter path played no part.

Candidates ruled out: an access leak (the unpublished item was never listed);
`ensure_conference_type` or per blog setup since BG52b or BG54a (the
administrator sees both items, and the plain gather fails the same way); the
plugin's order or set (the ranked assertion passes).

## The fix

The test builds its visitor as `gather_access_test` does: `UserContext::anonymous()`
with `access content`. It also asserts that an administrator lists both ranked
items, so the unpublished item's absence for the visitor can only be the
access check. Every original assertion stays.

Revert check: with the visitor's permissions emptied again, the test fails at
the visitor assertion with `[]`, exactly as on `main`; with the fix it passes
5 of 5 alone and 5 of 5 in its full target on pgvector.

## Never silently skipped again

The Test, Flake hunt and Coverage jobs run `pgvector/pgvector:pg16` (B575g's
mirror is not on `main`, so the image comes from Docker Hub like the
`postgres:16` it replaces) and set `TROVATO_TEST_REQUIRE_PGVECTOR=1`. With it
set, `common::semantic::pgvector_available` panics instead of answering no.
Checked on a plain `postgres:16`: without the flag the test skips and passes,
with it the test fails with "pgvector unavailable but
TROVATO_TEST_REQUIRE_PGVECTOR=1".

## A second failure: `semantic_embed_test` leaked the plugin's work

With pgvector, `semantic_embed_test` passed alone on a fresh database but
failed in a local `cargo test --all` (two tests: `left: 99, right: 0`
provider calls in `a_superseded_job_is_dropped_without_a_provider_call`, and
`"pending"` for `"indexed"` in `the_cron_sweep_fills_an_item_with_no_embedding`).
A test bug again, two of them:

1. **The sweep and the backfill reach every item, and the tests cleaned up
   only their own.** The cron sweep and the admin backfill queue an embed job
   and write an `item_embed_state` row for every item in the database they
   look at, and the drain embeds them. Each test removed only its own item's
   jobs, so on a database holding other targets' items the next test's drain
   served the leftovers: it counted provider calls it did not cause, and ran
   out of budget before its own item. After that local run the database held
   219 ready `trovato_semantic` embed jobs, 432 state rows and 199 `stub-embed`
   embeddings for items no test of the target created.
2. **The backfill test inherited the backfill's place.** The plugin keeps the
   backfill's offset in a variable; a backfill that ends on a short page
   stores that page's offset, so the next one reads only the oldest items
   (`query_items` lists newest changed first) and never the test's. The test
   reset the sweep's place but not the backfill's, so on a database of more
   than a page of items it failed every other run.

Proof, on the same database with the 444 items other targets had left, the
leaked rows cleared first:

- The target as on `main`, three runs: failed, passed, failed (five tests in
  the third, `left: 99, right: 0` among them), leaving 374 jobs, 460 state
  rows and 264 embeddings by the end.
- With only the cleanup fix: no rows left after any run, and the backfill
  test still failed every other run, `an item under another model is queued
  again`, `left: 0, right: 1`.
- With both fixes: 5 of 5, no rows left, the plugin's variables as before.
- The cursor fix reverted, with the backfill's place set to 400 as a short
  page leaves it: the same `left: 0, right: 1`; with it, the test passes.

The fix is in the test. Every serialized test takes its turn through
`serial_turn`, which preserves both cursors and records the plugin's rows
(`PluginRows`): it takes every queued job of the plugin out of the queue, so
the test's drain serves only jobs the test queued, and records every state
row and every embedding under the stub's model, whole. At cleanup, still
holding the lock, it puts the jobs back and restores the state rows and stub
model embeddings exactly, removing the ones the test added. Recording only
the queue's last id and the embedding ids would not do: a job queued before
the turn would be served and consumed by its drain, and an embedding the
drain rewrote keeps its id with the new vector. The regression test
`a_turn_puts_back_the_plugin_rows_it_found` seeds such a job, a stale state
row and a stub model embedding, runs a sweep and a drain that consume and
rewrite them, and checks every column comes back. With the job parking
reverted it fails at "the job is out of the queue"; with the embedding
restore reverted it fails at "the embedding is back" (same id, `[1,0,0]`
for `[0,0,1]`). The state snapshot is linear in the table: at 20,000 rows
the record, delete and upsert took 85, 21 and 166 ms. The backfill test resets the backfill's place before it
asks for a backfill, as the sweep test already did for the sweep. No assertion
changed. The plugin's behaviour, a backfill that ends on a short page starting
the next one there, is left as it is: it still reaches every item over
repeated backfills, as its documentation says.

## A third failure, first seen in CI: two tests shared conferences

With the access check test passing, the first CI run on pgvector after the
`semantic_embed_test` fix (run 49081871349, Test shard 2) failed
`semantic_plugin_test::the_plugin_ranks_the_same_ids_the_similarity_query_does`:

```
assertion `left == right` failed: the limit applies to rows
  left: [01a26e57-8d52-7616-9263-968e3f5164b0, 01a26e57-8d9b-7703-800c-953cf3d69f95]
 right: [01a26e57-9571-77ea-b3f7-35be142d0ab8]
```

The search with limit 100 had just returned all three items in order, so the
nearest item's embedding rows vanished between two searches. Nothing in the
test deletes them. The test ranked "the first three conferences by title",
and `ranked_ids_stay_access_checked`, which runs beside it in the same target,
creates `B359d Public Conf` and `B359d Hidden Conf`, which sort before every
seeded conference (`EuroRust 2026`, `RustConf 2026`, ...). When the ranking
test listed its items after the access test had created one, it took that item
as its nearest, and the access test's cleanup then deleted it and, by cascade,
its embeddings. The ids agree: the two left are seeded conferences created
about two seconds earlier in the same run, and the missing one was created
during it. Before B575k the access test always failed, but it failed at its
first visitor assertion, after creating its items, so the race was there,
narrower.

The fix is in the ranking test: it creates its own three conferences and
deletes them at its end, through the same helper the access test now uses.
After it the target passed 5 of 5 locally and the ranking test 3 of 3 alone,
leaving no conference behind.

## Every pgvector gated test

Every test that asks `common::semantic::pgvector_available` (the only gate;
no test calls a store's `is_available` any more since B359e). "Passes with
pgvector" is a run on a fresh `pgvector/pgvector:pg16` database.

| Test | Without pgvector | Passes with pgvector |
|---|---|---|
| `semantic_plugin_test::ranked_ids_stay_access_checked` | skipped | no before B575k, yes after |
| `semantic_plugin_test::the_plugin_ranks_the_same_ids_the_similarity_query_does` | checks the plugin answers no ids | alone yes; beside the access test it raced, fixed in B575k |
| `gather_semantic_test::embedding_search_feeds_gather_when_pgvector_available` | skipped | yes |
| `gather_semantic_test::semantic_relevance_order_default_and_sort_override` | skipped | yes |
| `semantic_embed_test::a_save_queues_the_embedding_and_the_drain_writes_it` | checks nothing is queued | yes |
| `semantic_embed_test::a_superseded_job_is_dropped_without_a_provider_call` | skipped | alone yes; after other targets no before B575k, yes after |
| `semantic_embed_test::a_provider_failure_dead_letters_and_marks_the_item_failed` | skipped | yes |
| `semantic_embed_test::with_ai_search_off_the_item_stays_pending` | skipped | yes |
| `semantic_embed_test::the_cron_sweep_fills_an_item_with_no_embedding` | skipped | alone yes; after other targets no before B575k, yes after |
| `semantic_embed_test::the_backfill_queues_items_not_indexed_under_the_current_model` | skipped | alone yes; after other targets no before B575k, yes after |
| `semantic_embed_test::a_turn_puts_back_the_plugin_rows_it_found` (new) | skipped | yes |
| `tenant_isolation_test::search_on_one_blog_finds_and_counts_only_that_blogs_items` (similarity rows) | those rows skipped | yes |
