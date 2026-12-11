# B575c: after the fix

Made on the Mac Studio on 2026-12-11 at commit 47a1f1f2 (the fix), the same
way as [b575c-before.md](b575c-before.md): `cargo test -p trovato-kernel
--lib`, twenty times, each run to the end. The plugin WASM was built by then,
so the two `tap::registry` tests that failed in every run before now pass.
The cause and the fix are in [b575c-causes.md](b575c-causes.md).

## Before and after

| Test | Before (full lib runs failed, of 20) | After (of 20) |
| --- | --- | --- |
| `routes::comment::tests::a_failed_thread_is_logged_at_error_once_with_the_template_and_message` | 2 | 0, and 0 at 7bcf08c4 |
| `services::comment::tests::repeated_unreadable_comment_answers_warn_once` | 1 | 0, and 0 at 7bcf08c4 |
| The named test alone | 0 of 20 | not rerun |

## The twenty runs on the fix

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

## Twenty more runs at 7bcf08c4

Commit 7bcf08c4 added a rebuild of the callsite interest at the start of
every capture, which closes the one window left when the global subscriber is
installed ([b575c-causes.md](b575c-causes.md)). The twenty runs were made
again on it, the same way:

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

## The forcing test, with the fix reverted

`test_log.rs` alone put back to the red commit 68025a6d, everything else at
the fix:

```
$ git show 68025a6d:crates/kernel/src/test_log.rs > crates/kernel/src/test_log.rs
$ cargo test -p trovato-kernel --lib test_log
thread 'test_log::tests::a_callsite_first_reached_on_another_thread_is_captured' panicked at crates/kernel/src/test_log.rs:79:13:
the capturing thread's event is captured, log was:

test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 3006 filtered out
```

And restored to the fix:

```
$ cargo test -p trovato-kernel --lib test_log
test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 3006 filtered out
```
