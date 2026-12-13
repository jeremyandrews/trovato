`semantic_plugin_test::ranked_ids_stay_access_checked` failed on every
database with pgvector: the anonymous gather over the plugin's ranked ids
listed nothing, not even the published item. It was a test bug, not an
access leak. The test ran the gather with `QueryContext::default()`, whose
viewer is a bare `UserContext::anonymous()` holding no permission at all,
while the anonymous role a real visitor has holds `access content`, which
viewing any item requires. The test now gives its visitor that permission,
as `gather_access_test` does, and also checks that an administrator sees
both ranked items, so the unpublished one being absent for the visitor can
only be the access check. The unpublished item still never reaches the
visitor.

CI never saw the failure because its PostgreSQL had no pgvector, so the
test returned early and reported green, as did most of the other pgvector
gated tests; the rest checked only their without pgvector fallback, or ran
without their similarity rows. The Test, Flake hunt and Coverage jobs now run
`pgvector/pgvector:pg16`, and set `TROVATO_TEST_REQUIRE_PGVECTOR=1`, which
turns `common::semantic::pgvector_available`'s "no" into a panic, so in CI
a pgvector gated test runs or fails and never silently skips. A local
database without pgvector still skips them.

Running them showed a second test bug, in `semantic_embed_test`: the cron
sweep and the backfill queue embed jobs and write state rows for every item
in the database, and each test removed only its own item's, so on a
database holding other targets' items the next test's drain served the
leftovers, counting provider calls it did not cause. The backfill test also
inherited the backfill's stored place, which after a short page points past
the test's items. Each test now takes the plugin's queued jobs out of the
queue for its turn and puts the plugin's jobs, state rows, stub model
embeddings and places back exactly at cleanup, and the backfill test starts the backfill
at the newest items, as the sweep test already did for the sweep.

A third, seen once CI ran them: `the_plugin_ranks_the_same_ids_the_similarity_query_does`
ranked "the first three conferences by title", which could be the access
check test's own items running beside it; that test's cleanup then deleted
them, and their embeddings, between two searches. The ranking test now
creates and removes its own three conferences.
