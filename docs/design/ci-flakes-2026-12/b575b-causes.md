# B575b: root causes of the flaky tests fixed in part 2

Each entry: what failed, what it shared with the tests beside it, the test
that forces the state, and the fix. The red runs are in
[b575b-red.md](b575b-red.md); before and after counts in
[b575b-before.md](b575b-before.md) and [b575b-after.md](b575b-after.md).

## import_job_test::the_command_removes_its_upload_only_once_the_job_is_over

**Seen:** `failed to delete file: No such file or directory (os error 2)` at
`import_job_test.rs:679`, in CI runs 48509108103, 48514900735 and
48579431949 (2026-12-10), Test shard 2.

**Shared:** the upload file. The test marks its job finished and then removes
the upload itself, as the `trovato import` command does. Every other test in
the binary that runs a server pass (`job::run_next`) first sweeps the uploads
of finished jobs (`remove_left_uploads`), and this job is one of them the
moment it is marked finished. Two removers, one file.

**Cause, in the product:** `LocalFileStorage::delete` checked
`path.exists()` and then called `remove_file`. A remover that saw the file,
lost it to the other remover, then tried to remove it, failed with `NotFound`,
which the code reported as an error. In production the same two removers
exist: a server's sweep and the command that handed the job over, or two
servers sweeping at once. S3 storage already took `NotFound` as removed.

**Forcing test:** `file::storage::tests::concurrent_deletes_of_one_file_all_succeed`
(unit test): eight removers released together by a barrier on one file, 200
rounds. It does not force the interleaving (a remover that finishes before
the others check passes on the old code); it makes it near certain: 646 of
1,600 removals failed with the same message before the fix, and every run of
it failed. Forcing it exactly would need a hook between the check and the
removal, which the fix removes.

**Fix:** remove in one step, and take `NotFound` as the file already removed
(logged as before).

## tenant_isolation_test::a_blog_assigns_only_its_own_roles_and_keeps_the_networks

**Seen:** `A's author grants changed: ["access content", "search content", ...]
to ["access content", "access content overview", ...]` at
`tenant_isolation_test.rs:7220`, CI runs 48287661989, 48559417081,
48564666002, Test shard 1. The two lists hold the same permissions; only the
order differs: the first is the order the seed wrote them, the second sorted.

**Shared:** the `role_permissions` table and its statistics. The table grows
with every role the suite creates, so Postgres's plan for
`SELECT permission FROM role_permissions WHERE role_id = $1` moves between a
sequential scan (rows in the order written) and an index scan on the primary
key `(role_id, permission)` (rows sorted), as autovacuum analyzes it.

**Cause, in the product:** `Role::get_permissions` had no order, so two reads
of the same rows could return them differently. A config export of a role
writes them in that order, so an export could change with nothing changed.

**Forcing test:** `user_role_assignment_test::a_roles_permissions_read_the_same_under_any_plan`
reads one role's permissions with index scans off, then with sequential scans
off. Red before the fix: `["search content", "access content", "post comments"]`
against `["access content", "post comments", "search content"]`.

**Fix:** `get_permissions` sorts what it reads. Sorted in Rust rather than with
`ORDER BY`, so the statement text the performance fixtures pin is unchanged.

## token_scopes_test::a_role_removed_mid_session_takes_effect_on_the_next_mcp_call

**Seen:** `the cache is stale, as on a server that has not heard of the change`,
CI runs 48240138196 and 48287661989 (2026-12-09), Test shard 3. A retry loop
(ten attempts at the setup) was added on 2026-12-09 to hide it.

**Shared:** the process's cache generations. The test warms the shared app's
permission cache, removes the role underneath it without invalidating, and
expects the cache to still hold the role. But every test in the binary that
makes a user or a role bumps the `permissions` generation, and the shared
app's watcher (polling every 250 ms) then clears its whole permission cache.
A poll landing between the warm and the read emptied the cache, and the setup
the test depends on was gone.

**Forcing test:** the test itself, with another test's role change (a bump
for some other user) landing between the removal and the read, and the
watchers given `SETTLE` to hear of it. Red on the shared app.

**Fix:** the test runs on a server of its own that reads its cache
generations from a Redis database of its own (index 9), where nothing bumps
them: every write in the process bumps the generations of the process's first
state, the shared app's, which is built first. Its watcher polls as usual and
finds nothing to clear, with no wait, no poll interval override and no timing
involved. That is what the test means: a server that has not heard of the
change. The retry loop is removed; the foreign bump stays in the test as the
proof, and with the test back on the shared app it fails every time.
