# B575m: after the fix

The same machine, day and method as [b575m-before.md](b575m-before.md), with
this change's test file: the fixture in a `tempfile` directory of its own and
the crypto provider installed. Each lane is its own copy of the test binary in
its own directory, started as a separate process at the same moment as the
other lane.

| Runs | What | Failed |
| --- | --- | --- |
| 1 | the whole target alone | 0 of 16 tests |
| 20 | both lanes run the whole target once, started together | 0 of 20 |
| 20 | both lanes run the test alone once (`--exact`), started together | 0 of 20 |
| 20 | both lanes run the test alone ten times back to back, at once | 0 of 20 (0 failures in 400 test runs) |
| 1 | both lanes run the test alone 100 times back to back, at once | 0 of 200 test runs |

No `trovato_e2e_bystander_gate*` directory was left in the temporary
directory after these runs.
