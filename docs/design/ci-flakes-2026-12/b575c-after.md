# B575c: after the fix

Every series is `cargo test -p trovato-kernel --lib` on the Mac Studio,
twenty times, each run to the end, with the plugin WASM built. The cause and
the fix are in [b575c-causes.md](b575c-causes.md); the series before the fix
are in [b575c-before.md](b575c-before.md).

## Before and after

Runs that failed, of 20:

| Test | Before, 767b64a4 (plugin WASM not built) | Before, 767b64a4 (plugin WASM built) | 47a1f1f2 | 7bcf08c4 | 28c0e5d8 (final) |
| --- | --- | --- | --- | --- | --- |
| `routes::comment::tests::a_failed_thread_is_logged_at_error_once_with_the_template_and_message` | 2 | 2 | 0 | 0 | 0 |
| `services::comment::tests::repeated_unreadable_comment_answers_warn_once` | 1 | 2 | 0 | 0 | 0 |

The named test alone, before the fix: 0 of 20.

47a1f1f2 is the global capture installed by the first capture; 7bcf08c4
added a rebuild of the callsite interest at the start of every capture;
28c0e5d8 installs the capture before `main`, drops that rebuild, and has
`origin/main` merged in.

## The twenty runs on the final code, 28c0e5d8

| Run | named test | services warn_once sibling | lib result |
| --- | --- | --- | --- |
| 1 | ok | ok | ok. 3026 passed; 0 failed; 1 ignored |
| 2 | ok | ok | ok. 3026 passed; 0 failed; 1 ignored |
| 3 | ok | ok | ok. 3026 passed; 0 failed; 1 ignored |
| 4 | ok | ok | ok. 3026 passed; 0 failed; 1 ignored |
| 5 | ok | ok | ok. 3026 passed; 0 failed; 1 ignored |
| 6 | ok | ok | ok. 3026 passed; 0 failed; 1 ignored |
| 7 | ok | ok | ok. 3026 passed; 0 failed; 1 ignored |
| 8 | ok | ok | ok. 3026 passed; 0 failed; 1 ignored |
| 9 | ok | ok | ok. 3026 passed; 0 failed; 1 ignored |
| 10 | ok | ok | ok. 3026 passed; 0 failed; 1 ignored |
| 11 | ok | ok | ok. 3026 passed; 0 failed; 1 ignored |
| 12 | ok | ok | ok. 3026 passed; 0 failed; 1 ignored |
| 13 | ok | ok | ok. 3026 passed; 0 failed; 1 ignored |
| 14 | ok | ok | ok. 3026 passed; 0 failed; 1 ignored |
| 15 | ok | ok | ok. 3026 passed; 0 failed; 1 ignored |
| 16 | ok | ok | ok. 3026 passed; 0 failed; 1 ignored |
| 17 | ok | ok | ok. 3026 passed; 0 failed; 1 ignored |
| 18 | ok | ok | ok. 3026 passed; 0 failed; 1 ignored |
| 19 | ok | ok | ok. 3026 passed; 0 failed; 1 ignored |
| 20 | ok | ok | ok. 3026 passed; 0 failed; 1 ignored |

## The forcing tests, with the fix reverted

Each check puts only `crates/kernel/src/test_log.rs` back to an earlier
commit, at 28c0e5d8, then restores it.

The scoped capture the tests had (68025a6d):

```
$ git show 68025a6d:crates/kernel/src/test_log.rs > crates/kernel/src/test_log.rs
$ cargo test -p trovato-kernel --lib test_log
thread 'test_log::tests::a_callsite_first_reached_on_another_thread_is_captured' panicked at crates/kernel/src/test_log.rs:79:13:
test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 3025 filtered out
```

The global capture installed by the first capture (d9397df2):

```
$ git show d9397df2:crates/kernel/src/test_log.rs > crates/kernel/src/test_log.rs
$ cargo test -p trovato-kernel --lib test_log
test test_log::tests::a_callsite_first_reached_on_another_thread_is_captured ... ok
test test_log::tests::the_capture_is_installed_before_any_test_runs ... FAILED
no process wide subscriber before the first capture
test result: FAILED. 1 passed; 1 failed; 0 ignored; 0 measured; 3025 filtered out
```

Restored to the fix:

```
$ cargo test -p trovato-kernel --lib test_log
test test_log::tests::the_capture_is_installed_before_any_test_runs ... ok
test test_log::tests::a_callsite_first_reached_on_another_thread_is_captured ... ok
test result: ok. 2 passed; 0 failed; 0 ignored; 0 measured; 3025 filtered out
```

## The earlier series

At 47a1f1f2:

| Run | named test | services warn_once sibling | lib result |
| --- | --- | --- | --- |
| 1 | ok | ok | ok. 3006 passed; 0 failed; 1 ignored |
| 2 | ok | ok | ok. 3006 passed; 0 failed; 1 ignored |
| 3 | ok | ok | ok. 3006 passed; 0 failed; 1 ignored |
| 4 | ok | ok | ok. 3006 passed; 0 failed; 1 ignored |
| 5 | ok | ok | ok. 3006 passed; 0 failed; 1 ignored |
| 6 | ok | ok | ok. 3006 passed; 0 failed; 1 ignored |
| 7 | ok | ok | ok. 3006 passed; 0 failed; 1 ignored |
| 8 | ok | ok | ok. 3006 passed; 0 failed; 1 ignored |
| 9 | ok | ok | ok. 3006 passed; 0 failed; 1 ignored |
| 10 | ok | ok | ok. 3006 passed; 0 failed; 1 ignored |
| 11 | ok | ok | ok. 3006 passed; 0 failed; 1 ignored |
| 12 | ok | ok | ok. 3006 passed; 0 failed; 1 ignored |
| 13 | ok | ok | ok. 3006 passed; 0 failed; 1 ignored |
| 14 | ok | ok | ok. 3006 passed; 0 failed; 1 ignored |
| 15 | ok | ok | ok. 3006 passed; 0 failed; 1 ignored |
| 16 | ok | ok | ok. 3006 passed; 0 failed; 1 ignored |
| 17 | ok | ok | ok. 3006 passed; 0 failed; 1 ignored |
| 18 | ok | ok | ok. 3006 passed; 0 failed; 1 ignored |
| 19 | ok | ok | ok. 3006 passed; 0 failed; 1 ignored |
| 20 | ok | ok | ok. 3006 passed; 0 failed; 1 ignored |

At 7bcf08c4:

| Run | named test | services warn_once sibling | lib result |
| --- | --- | --- | --- |
| 1 | ok | ok | ok. 3006 passed; 0 failed; 1 ignored |
| 2 | ok | ok | ok. 3006 passed; 0 failed; 1 ignored |
| 3 | ok | ok | ok. 3006 passed; 0 failed; 1 ignored |
| 4 | ok | ok | ok. 3006 passed; 0 failed; 1 ignored |
| 5 | ok | ok | ok. 3006 passed; 0 failed; 1 ignored |
| 6 | ok | ok | ok. 3006 passed; 0 failed; 1 ignored |
| 7 | ok | ok | ok. 3006 passed; 0 failed; 1 ignored |
| 8 | ok | ok | ok. 3006 passed; 0 failed; 1 ignored |
| 9 | ok | ok | ok. 3006 passed; 0 failed; 1 ignored |
| 10 | ok | ok | ok. 3006 passed; 0 failed; 1 ignored |
| 11 | ok | ok | ok. 3006 passed; 0 failed; 1 ignored |
| 12 | ok | ok | ok. 3006 passed; 0 failed; 1 ignored |
| 13 | ok | ok | ok. 3006 passed; 0 failed; 1 ignored |
| 14 | ok | ok | ok. 3006 passed; 0 failed; 1 ignored |
| 15 | ok | ok | ok. 3006 passed; 0 failed; 1 ignored |
| 16 | ok | ok | ok. 3006 passed; 0 failed; 1 ignored |
| 17 | ok | ok | ok. 3006 passed; 0 failed; 1 ignored |
| 18 | ok | ok | ok. 3006 passed; 0 failed; 1 ignored |
| 19 | ok | ok | ok. 3006 passed; 0 failed; 1 ignored |
| 20 | ok | ok | ok. 3006 passed; 0 failed; 1 ignored |
