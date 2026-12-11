# B575c: why the comment thread log test lost its line

## The symptom

`routes::comment::tests::a_failed_thread_is_logged_at_error_once_with_the_template_and_message`
failed in 2 of 20 full kernel lib runs on the Mac Studio and in none of 20
runs alone ([b575c-before.md](b575c-before.md)). When it failed the capture
was empty: not a wrong line, no line at all. Its sibling
`services::comment::tests::repeated_unreadable_comment_answers_warn_once`
failed the same way in 1 of the 20.

## The cause

The tests captured logs with `tracing::subscriber::with_default`, a
subscriber scoped to the test's own thread. `tracing` decides whether a
callsite (one `error!`, `warn!` and so on in the source) is wanted once, the
first time any thread reaches it, and caches the answer process wide
(`tracing-core` 0.1.36, `callsite.rs`):

1. Every subscriber made into a `Dispatch`, scoped or global, is registered
   in one process wide list. After each registration `tracing-core` sets
   `has_just_one` to whether one live dispatcher or fewer is left in it.
2. When a callsite is first reached, `DefaultCallsite::register` computes its
   interest. With `has_just_one` set, it does not walk the list; it asks the
   default dispatcher of the thread that reached the callsite.
3. A unit test thread has no subscriber of its own and the lib test binary
   installs no global one, so that default is `NoSubscriber`, whose answer is
   `Interest::never()`. The callsite is cached as never wanted.
4. Every later event at that callsite, on every thread, stops at the cached
   `never` before any subscriber is asked, including the event the capturing
   test emits under its own `with_default` subscriber.

So the test lost its line whenever, during its capture, its own subscriber
was the only live dispatcher in the process and another test thread reached
the `error!` in `thread_render_failed` for the first time. The comment tests
beside it do exactly that: `a_failed_thread_tells_an_administrator_and_no_one_else`
calls `thread_render_failed` with a new template and no subscriber. Alone,
no other thread reaches the callsite, so the test always passed. A second
ordering has the same result: the other thread starts registering the
callsite before the capture's `Dispatch` exists, the capture's registration
rebuilds every callsite, and the other thread then stores its stale `never`
over that rebuild.

The UUID in the template name rules out a shared template, and the
once per template guard is not involved: the guard returned true (the
assertion saw zero lines, not one line from another test), and the event was
then dropped by `tracing`'s cache. No test installs a global subscriber or a
`LevelFilter` that could win instead.

## It is not a product bug

`trovato serve` and every other command install one global subscriber at
start (`telemetry::subscriber(...).init()` in `main.rs`) and no scoped ones.
With `has_just_one` set, the dispatcher asked is then the global one on every
thread, so its answer is the right one. The cache goes wrong only when the
only live dispatcher is scoped to a thread other than the one reaching the
callsite, which happens only in tests. `thread_render_failed` is unchanged.

## The proof

`test_log::tests::a_callsite_first_reached_on_another_thread_is_captured`
(`crates/kernel/src/test_log.rs`) forces the interleaving. It re-runs itself
in a child process, so no other test's dispatcher is alive, starts a capture,
reaches an `error!` callsite first from a spawned thread with no subscriber,
then reaches it from the capturing thread, and asserts the capturing thread's
event was captured and the spawned thread's was not.

With the capture as the tests had it (a `with_default` fmt subscriber),
commit 68025a6d, it failed in 10 of 10 runs:

```
thread 'test_log::tests::a_callsite_first_reached_on_another_thread_is_captured' panicked at crates/kernel/src/test_log.rs:79:13:
the capturing thread's event is captured, log was:

test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 3006 filtered out
```

## The fix

`crate::test_log::capture_logs(level, f)` captures through one subscriber
installed as the process default before `main` runs, by a constructor (the
`ctor` crate, a dev dependency of the kernel only). Its outer layer answers
every callsite with `Interest::sometimes()`, so no callsite can be cached as
never (`Interest::and` of `sometimes` with anything is `sometimes`, and with
a global dispatcher always live, `has_just_one` can only hold when it is the
only one, when the thread asked falls back to it).

It is installed before `main`, not by the first capture, because a lazy
installation leaves a window: `DefaultCallsite::register` computes a new
callsite's interest without holding the dispatcher registry's lock and
stores it afterwards, so a thread that began registering a callsite before
the installation can compute `never` and store it after the installation's
rebuild of every callsite. Calling `tracing::callsite::rebuild_interest_cache()`
at the start of every capture (as 7bcf08c4 did) only narrows that window,
since the stale store can still land after the rebuild, and rescans every
callsite in the process on every capture. Before `main` no test thread
exists, so no registration can have begun; the rebuild is gone.
`test_log::tests::the_capture_is_installed_before_any_test_runs` runs alone
in a child process, never captures, and asserts a process wide subscriber is
already set; with the lazy installation it fails.

The integration tests remove the same cause the same way, with a global
`NoSubscriber` (`kernel-test-common`'s `scoped_subscribers_see_every_callsite`);
the unit tests need a global subscriber that also captures, so they cannot
share it. It then decides per event, on the
emitting thread, whether that thread is inside `capture_logs` and at what
level; a `fmt` layer writes the event into that thread's buffer. A thread
that is not capturing gets nothing written and other tests' scoped
subscribers are untouched.

The four lib tests that captured a callsite other threads also reach now
capture through it, with their assertions unchanged:

| Test | Callsite other threads reach |
| --- | --- |
| `routes::comment::tests::a_failed_thread_is_logged_at_error_once_with_the_template_and_message` | `thread_render_failed`'s `error!` |
| `services::comment::tests::repeated_unreadable_comment_answers_warn_once` | `access::warn_unreadable`'s `warn!` |
| `host::ai::tests::an_unknown_decision_from_a_newer_plugin_counts_as_allow` | `aggregate_ai_request_decisions`'s `warn!` |
| `tap::dispatcher::tests::queue_worker_logs_kernel_diagnostics_at_error_level` | `log_tap_failure`'s `error!` |

Each keeps the level its subscriber had: `TRACE`, the `fmt` default `INFO`,
`TRACE` and `ERROR`.

Left as they are: `system_log`'s tests capture only callsites written inside
their own closures, `telemetry`'s `notice_enabled` asks one callsite only it
uses, and `telemetry::query_listener`'s tests emit only through a helper no
thread without a subscriber calls. None of those callsites can be reached
first by another thread.

With the fix the forcing test passes, and with only `test_log.rs` put back to
the red commit it fails again (see [b575c-after.md](b575c-after.md)).
