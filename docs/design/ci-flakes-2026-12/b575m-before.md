# B575m: before the fix

The test is
`e2e_invocation_test::caller_gate_rejects_undeclared_plugin_api_at_load`
(`crates/kernel/tests/e2e_invocation_test.rs`). Every run was made on the Mac
Studio on 2026-12-13 at `origin/main` beca3754f. The target needs no database
or Redis.

Each lane is its own copy of the test binary in its own directory
(`$CARGO_TARGET_DIR/b575m-lanes/<build>-a` and `-b`), started as a separate
process at the same moment as the other lane, from `crates/kernel` as cargo
runs it, with the same temporary directory, as two local shard lanes would be.

## Two builds

On `origin/main` the whole target does not pass alone at all: 14 of its 16
tests panic with rustls' "No provider set" when they build the HTTP client,
because nothing in the target installs the process crypto provider that
`main` and the `TestApp` fixture install. In CI the target only ever runs
inside a shard bundle beside tests that install it. So the paired runs below
use `origin/main` with one change, the provider installed in the target's
`request_state` (part of this fix), and the fixed temp path untouched.

| Build | Run | Failed |
| --- | --- | --- |
| `origin/main` beca3754f | the whole target alone, once | 14 of 16 tests ("No provider set") |
| `origin/main` plus the provider | the whole target alone, once | 0 of 16 tests |

## The tables

`origin/main` plus the provider, fixed path `trovato_e2e_bystander_gate`:

| Runs | What | Failed |
| --- | --- | --- |
| 20 | both lanes run the whole target once, started together | 0 of 20 |
| 20 | both lanes run the test alone once (`--exact`), started together | **1 of 20** |
| 20 | both lanes run the test alone ten times back to back, at once | **10 of 20** (14 failures in 400 test runs) |
| 1 | both lanes run the test alone 100 times back to back, at once | **6 of 200** test runs |

The whole target runs sixteen tests on many threads and its start takes
longer than the window, so two copies started together rarely meet in it;
the test alone starts in a few milliseconds and meets the other lane's copy
far more often. A busy machine running two full shard lanes widens and
narrows the window at random, which is where it was seen.

## The failures

Two messages, both from the other process sharing the path (line numbers are
those of the build with the provider, four lines below `origin/main`'s). It
removed the directory after its own load, between this one's write and its
load:

```
thread 'caller_gate_rejects_undeclared_plugin_api_at_load' panicked at crates/kernel/tests/e2e_invocation_test.rs:259:5:
expected the declarative plugin-api caller-gate error, got: No such file or directory (os error 2)
```

or `create_dir_all` itself failed while the other process was removing and
creating the same directory:

```
thread 'caller_gate_rejects_undeclared_plugin_api_at_load' panicked at crates/kernel/tests/e2e_invocation_test.rs:241:35:
called `Result::unwrap()` on an `Err` value: Os { code: 17, kind: AlreadyExists, message: "File exists" }
```

The causes and every other fixed path are in [b575m-causes.md](b575m-causes.md).
