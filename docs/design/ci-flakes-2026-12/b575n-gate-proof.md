# B575n: the flake gate catches each known cause

The flake gate (`scripts/flake-gate.sh`; docs/testing-ci.md, "The flake gate")
was run against three deliberately flaky scratch tests, one per cause a check
of this kind can catch, and against the same tests made isolated. The scratch
tests lived on scratch branches (`b575n-scratch-flakes` locally,
`b575n-scratch-ci-isolated` and `b575n-scratch-ci-flaky` on GitHub), never
merged. The fourth cause, a skip where CI lacks an extension, is a lint
(`scripts/flake-lint.sh`), not a gate run: a skip passes every repetition.

Each case was one new integration target in `crates/kernel/`, so the gate
selected that target's tests and nothing else. Each gate invocation is 20
runs of two concurrent processes (one database, one Redis, one temporary
directory), `--test-threads=32` on a Mac Studio, a fresh base seed each time;
it stops at the first failing run.

## The scratch tests

| Cause | Flaky version | Isolated version |
| --- | --- | --- |
| A fixed path under the temporary directory | `fixture_files_round_trip` writes 200 files under `temp_dir()/trovato_b575n_scratch_fixture`, reads them back and removes the directory | the same work in `tempfile::tempdir()` |
| A shared fixture row two tests mutate | `writer_one_reads_its_value` and `writer_two_reads_its_value` (the second after 200 ms of setup) each write the `site_config` row `b575n_scratch_shared` and read their value back | each writes a row of its own, keyed by `common::owned_name`, removed by `common::defer_cleanup` |
| An order dependent assertion | `b_the_seed_is_read` asserts a static that `a_seed_is_written` sets, true only when the other test ran first | each test seeds the state it reads |

## Results, local (10 gate invocations per row)

| Cause | Version | Gate failed | Run it failed in | One plain `cargo test` of the target |
| --- | --- | --- | --- | --- |
| Fixed temporary path | flaky | 10 of 10 | 1 (seven times), 2, 3, 4 | passed 5 of 5 |
| Fixed temporary path | isolated | 0 of 10 | (20 of 20, about 1 s) | |
| Shared fixture row | flaky | 9 of 10 | 1, 1, 3, 3, 6, 8, 10, 18, 18 | passed 6 of 6 |
| Shared fixture row | isolated | 0 of 10 | (20 of 20, about 46 s) | |
| Order dependent assertion | flaky | 10 of 10 | 1 (nine times), 2 | passed 2 of 5 |
| Order dependent assertion | isolated | 0 of 10 | (20 of 20, under 1 s) | |

The shared row flake is a timing race, like the real ones: one plain run
never showed it, and the gate missed it once in ten invocations. Every other
flaky case failed the gate every time.

One failing run, quoted (shared row, `docs/design` keeps the seed so it
repeats):

```
flake gate: 2 selected test(s) in 1 binary unit(s), 20 runs of two concurrent lanes, --test-threads=32, base seed 508699210
  trovato-kernel b575n_scratch_shared_row_test: 2 selected, 0 beside them
  run 1/20: 2 process(es), ok in 2 s
  run 2/20: 2 process(es), ok in 2 s
  run 3/20: 2 process(es), FAILED in 2 s
::error::flake gate: trovato-kernel b575n_scratch_shared_row_test: writer_two_reads_its_value failed (selected) in run 3 of 20, lane B, seed 508699215 (base seed 508699210)
  (cd .../crates/kernel && RUSTC_BOOTSTRAP=1 .../b575n_scratch_shared_row_test-67fd30b08367af11 --exact writer_one_reads_its_value writer_two_reads_its_value --test-threads=32 -Z unstable-options --shuffle-seed=508699215)
  or the whole gate: FLAKE_GATE_SEED=508699210 ./scripts/flake-gate.sh
thread 'writer_two_reads_its_value' panicked at crates/kernel/tests/b575n_scratch_shared_row_test.rs:28:5:
  left: Number(1)
 right: Number(2)
flake gate: FAILED in run 3 of 20, after 6 s
```

## Results, CI

The *Flake gate* job of `ci.yml`, on dispatched runs of the scratch branches
(`gh workflow run ci.yml --ref <branch> -f runs=0`), from Build tests'
prebuilt bundle on a four core hosted runner, `--test-threads=4`:

| Branch | Selected | Result | The gate's own run | Whole job |
| --- | --- | --- | --- | --- |
| `b575n-scratch-ci-isolated`, the three isolated versions (run 49117358733) | 5 tests in 3 targets | passed, 20 of 20 | 62 s | 2 min 38 s, from its start to its end, with the services, MinIO and the artifact |
| `b575n-scratch-ci-flaky`, the fixed temporary path (run 49117361678) | | failed at the flake lint, before the gate: the lint sees this cause in the source | | 46 s |
| `b575n-scratch-ci-flaky`, the shared row, with the other two isolated (run 49118786907) | 5 tests in 3 targets | failed in run 19 of 20, lane B, seed 744032540 (base seed 744032503): `left: Number(1)`, `right: Number(2)` | 42 s to the failure | 2 min 54 s |

The job waits for Build tests' artifact as a Test shard does; that wait
(about eight minutes on a pull request) is Build tests' time, not the gate's.

## Found on the way

The gate's first run, on a draft of this branch whose test helper shared a
name with a local helper in `zz_operator_cli_test`, selected that whole
target and failed it in its first run: eleven tests panicked with "No
provider set" in reqwest. The target's tests rely on another test (or
`TestApp`) installing the rustls crypto provider first, so run as a selection
they fail. That is the order dependence the gate exists to catch, in an
existing test; it is not fixed here (B575m's pull request fixes the same cause
in `e2e_invocation_test`).
