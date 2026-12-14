# B602: before the fix

The failure is CI run 49012543490, job "Test (shard 3/4)", on the branch of
B575i (head `76d1f534`), whose raised `cache_test` weight had moved targets
between shards. That shard ran 108 targets, two passes against one database.
`admin_i18n_test` passed in pass 1 and failed in pass 2:

```
admin_i18n_test::every_admin_page_passes_all_its_interface_text_through_the_translation_function
panicked at crates/kernel/tests/admin_i18n_test.rs:352:9:
1 of 117 admin page types print text that never passed through t():
/admin/reports/log (Site log, Reports, Trovato)
    =false
    =true
```

In the same pass,
`every_front_end_page_passes_all_its_interface_text_through_the_translation_function`
failed with `http::Error(InvalidUri(TooLong))` at line 47: a front-end link
that grows with each hop. That half was already fixed on `main` by #607
(B597b), which caps a followed link at 2048 bytes; it is not this change.

The targets that ran before `admin_i18n_test` in pass 2 were the whole shard
(pass 1), in this order: `trovato-mcp ai_switch_test`, `trovato-mcp
stage_tools_test`, then the 106 kernel targets alphabetically, among them
`text_translate_slot_test`, the leaker (see `b602-causes.md`). The full list is
in the job log; three of its targets no longer exist on `main`
(`ai_switch_test` and `stage_tools_test` went with the MCP crate in #603,
`vector_store_test` with #605).

## Leaker then reader, 20 times

On the Mac Studio, 2026-12-14, at `origin/main` 0e1ad0e1, against a private
`postgres:16` and `redis:7`, one database for all runs. One iteration:
delete any AI switch row the leaker wrote (so the iterations are
independent), run the leaker
`text_translate_slot_test::the_ai_switch_hides_the_built_in_action_and_stops_the_call`,
count the rows it left, then run the reader
`admin_i18n_test::every_admin_page_passes_all_its_interface_text_through_the_translation_function`.
Never stopping at a failure. The leaker "as at 76d1f534" is `main`'s test with
the cleanup #607 added removed, which is the test as it ran in the failing
job; the templates are `main`'s.

| Leaker | Runs | Rows left by the leaker each run | Reader failed | Reader's message |
| --- | --- | --- | --- | --- |
| as at 76d1f534 (no cleanup) | 20 | 2 | **20** | `=false`, `=true` on `/admin/reports/log`, every run |
| as on `main` (cleanup since #607) | 20 | 0 | 0 | |

So the leak alone decides the result, every time, and `main` hides it only
because the one known writer now cleans up: any other AI switch row on the
site log (a test killed before its cleanup ran, a long lived local database,
the next test that turns the switch) fails the reader the same way.
