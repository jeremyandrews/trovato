# B575l before: moderation_workflows_test

`trovato-kernel::moderation_workflows_test`, weight 5.0 in
`.config/ci-test-weights.txt`, so a limit of 15 s in the "Test time budgets"
job. Ten full local runs of the built binary (8 cores, local PostgreSQL and
Redis), libtest's `finished in`, sorted:

| Run | 1 | 2 | 3 | 4 | 5 | 6 | 7 | 8 | 9 | 10 |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| Seconds | 11.36 | 12.08 | 12.12 | 12.38 | 12.46 | 12.51 | 12.53 | 12.67 | 12.83 | 13.46 |

Slowest 13.46 s, against a limit of 15 s: 10 percent of headroom. On PR 604 CI
measured 16.0 s and 15.4 s.

Each test's own time with `--test-threads=1`, so nothing waits on anything:

| Test | Seconds |
| --- | --- |
| a_background_status_save_publishes_from_approved_and_is_refused_from_draft (first, pays the shared app start) | 5.88 |
| config_export_then_import_into_a_clean_database_keeps_the_workflow_and_assignment | 4.68 |
| the other 18 tests | 0.006 to 0.37 each, about 2.6 in all |

The job logs of earlier main runs are not reachable from this environment (no
GitHub credential), so there is no CI history in this table.

The table above is wall time, one figure per run. It does not hold each
test's time per run under four threads, and it is not the figure the gate
compares (the sum of tests' own times in the faster pass, doubled, divided by
the runner's calibration, lock waits included). The single threaded table is
the only per test breakdown recorded.
