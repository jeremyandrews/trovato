# B575o after

Same machine, load and method as `b575o-before.md`.

| Series | Runs | Failures |
| --- | --- | --- |
| membership test alone under load | 20 | 0 |
| `tenant_isolation_test` target, two lanes | 20 | 0 |
| `zz_operator_cli_test` target, two lanes | 20 | 0 |

Second round, commit with the corrected membership fixture, built with the
workspace feature set (`cargo test --workspace --test ...`), eight busy loop
processes, `--test-threads 1`, each run a fresh process:

| Series | Runs | Failures |
| --- | --- | --- |
| membership test alone under load | 20 | 0 |
| installer test and the port test alone under load | 20 | 0 |

Not rerun this round: the two lane target series and 20 passes of each CI
shard with two concurrent lanes. A target binary built with `-p trovato-kernel`
alone has no TLS provider, which fails the installer test regardless of this
change, so the series use the workspace build.
