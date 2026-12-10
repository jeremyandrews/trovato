# B575b forcing tests, red before their fixes

Run on the Mac Studio against a private postgres:16 and redis:7, commit
before the fixes (forcing tests only), `RUST_TEST_THREADS=4`.

```
cargo test -p trovato-kernel --lib concurrent_deletes_of_one_file
test file::storage::tests::concurrent_deletes_of_one_file_all_succeed ... FAILED
646 failed: ["local://race-0.json: failed to delete file: No such file or directory (os error 2)", ...]

test an_import_of_several_redirects_bumps_the_cache_once ... FAILED
---- an_import_of_several_redirects_bumps_the_cache_once stdout ----
thread 'an_import_of_several_redirects_bumps_the_cache_once' (224337073) panicked at crates/kernel/tests/import_test.rs:900:9:
    an_import_of_several_redirects_bumps_the_cache_once
test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 17 filtered out; finished in 2.37s
test a_role_removed_mid_session_takes_effect_on_the_next_mcp_call ... FAILED
thread 'a_role_removed_mid_session_takes_effect_on_the_next_mcp_call' (224337499) panicked at crates/kernel/tests/token_scopes_test.rs:349:9:
the cache is stale, as on a server that has not heard of the change
test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 13 filtered out; finished in 2.37s
test a_roles_permissions_read_the_same_under_any_plan ... FAILED
thread 'a_roles_permissions_read_the_same_under_any_plan' (224337982) panicked at crates/kernel/tests/user_role_assignment_test.rs:907:9:
assertion `left == right` failed: one order under either plan
  left: ["search content", "access content", "post comments"]
 right: ["access content", "post comments", "search content"]
test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 16 filtered out; finished in 1.35s
```

The `import_test` forcing change above was reverted: the test failed 0 of 20
full local runs and in none of the 44 failed CI runs read for this work, so by
this run's rule it is reported as not reproduced, with no change. Its forcing
change shows the cause (the shared `redirects` counter) and is described in
the pull request as a follow up.

Rechecked after the token test moved to a Redis database of its own and the
order test asserted the sorted order, with each fix taken out again:

```
test a_role_removed_mid_session_takes_effect_on_the_next_mcp_call ... FAILED
thread 'a_role_removed_mid_session_takes_effect_on_the_next_mcp_call' (226232519) panicked at crates/kernel/tests/token_scopes_test.rs:378:9:
the cache is stale, as on a server that has not heard of the change
test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 13 filtered out; finished in 2.50s
test a_roles_permissions_read_the_same_under_any_plan ... FAILED
thread 'a_roles_permissions_read_the_same_under_any_plan' (226233319) panicked at crates/kernel/tests/user_role_assignment_test.rs:908:9:
assertion `left == right` failed: sorted under a sequential scan
  left: ["search content", "access content", "post comments"]
 right: ["access content", "post comments", "search content"]
test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 16 filtered out; finished in 1.32s
```
