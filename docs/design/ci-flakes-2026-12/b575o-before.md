# B575o before

Local PostgreSQL 16 and Redis, commit d8310ca7, eight busy loop processes
for the load series, `RUST_TEST_THREADS=4`. Two lanes means the two targets
ran at the same time, 20 runs each, each run a whole target.

| Series | Runs | Failures | Message |
| --- | --- | --- | --- |
| membership test alone under load | 20 | 2 | `median add took 74.195105ms for a known name, 5.53983ms for an unknown one` (run 7); `73.497704ms` against `5.098928ms` (run 18) |
| `tenant_isolation_test` target, two lanes | 20 | 2 | `median add took 5.398831ms for a known name, 79.320272ms for an unknown one` (run 1); `8.7037ms` against `86.301233ms` (run 17) |
| `zz_operator_cli_test` target, two lanes | 20 | 0 | none; the port race is 1 in 20 or rarer, see the causes |
| installer test alone under load | not run | | a single test run alone fails here before the fix with "No provider set", a harness limit of running one test of the target by name outside the workspace build, not this flake |

One pass of the CI shard that holds `zz_operator_cli_test` (two passes, one
database) through `scripts/ci-flake-hunt.sh` also ran clean.
