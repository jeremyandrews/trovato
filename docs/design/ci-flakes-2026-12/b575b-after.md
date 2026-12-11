# B575b: after the fixes

The same runs as [b575b-before.md](b575b-before.md), on the fixed code, for the
targets this change touched.

| Target | Before (CI, failed runs) | Before (Studio, of 20) | After (Studio, of 20) |
| --- | --- | --- | --- |
| import_job_test | 3 | 0 of 20 | 0 of 20 |
| tenant_isolation_test | 3 | 0 of 20 | 0 of 20 |
| token_scopes_test | 2 | 0 of 20 | 0 of 20 |

Each forcing test, red on the code before its fix and green after:

| Forcing test | Before the fix | After |
| --- | --- | --- |
| `file::storage::tests::concurrent_deletes_of_one_file_all_succeed` | FAILED, 646 removals failed | ok |
| `user_role_assignment_test::a_roles_permissions_read_the_same_under_any_plan` | FAILED, two orders | ok |
| `token_scopes_test::a_role_removed_mid_session_takes_effect_on_the_next_mcp_call` | FAILED, "the cache is stale" | ok |
