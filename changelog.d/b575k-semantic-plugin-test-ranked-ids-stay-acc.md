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
test, and every other pgvector gated test, returned early and reported
green. The Test, Flake hunt and Coverage jobs now run
`pgvector/pgvector:pg16`, and set `TROVATO_TEST_REQUIRE_PGVECTOR=1`, which
turns `common::semantic::pgvector_available`'s "no" into a panic, so in CI
a pgvector gated test runs or fails and never silently skips. A local
database without pgvector still skips them.
