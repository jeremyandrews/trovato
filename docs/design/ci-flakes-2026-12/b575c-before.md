# B575c: before the fix

The test is
`routes::comment::tests::a_failed_thread_is_logged_at_error_once_with_the_template_and_message`
(`crates/kernel/src/routes/comment.rs`). Both tables were made on the Mac
Studio on 2026-12-11 at `origin/main` 767b64a4, with no change to the code.

## Twenty full kernel lib runs

Each run is `cargo test -p trovato-kernel --lib`, the kernel's share of the
local gate's `cargo test --all --lib`, run to the end whatever failed. The two
`tap::registry` tests failed in every run because the plugin WASM had not
been built yet in this checkout; they are not part of this flake.

The named test failed in **2 of 20** runs. Its sibling
`services::comment::tests::repeated_unreadable_comment_answers_warn_once`,
which captures its log the same way, failed in 1 of 20.

| Run | named test | services warn_once sibling | other failures |
| --- | --- | --- | --- |
| 1 | ok | ok | tap::registry x2 (plugin WASM not built) |
| 2 | ok | ok | tap::registry x2 (plugin WASM not built) |
| 3 | ok | ok | tap::registry x2 (plugin WASM not built) |
| 4 | ok | ok | tap::registry x2 (plugin WASM not built) |
| 5 | ok | ok | tap::registry x2 (plugin WASM not built) |
| 6 | ok | ok | tap::registry x2 (plugin WASM not built) |
| 7 | ok | ok | tap::registry x2 (plugin WASM not built) |
| 8 | ok | ok | tap::registry x2 (plugin WASM not built) |
| 9 | ok | ok | tap::registry x2 (plugin WASM not built) |
| 10 | ok | ok | tap::registry x2 (plugin WASM not built) |
| 11 | ok | ok | tap::registry x2 (plugin WASM not built) |
| 12 | ok | ok | tap::registry x2 (plugin WASM not built) |
| 13 | FAILED | ok | tap::registry x2 (plugin WASM not built) |
| 14 | ok | ok | tap::registry x2 (plugin WASM not built) |
| 15 | ok | ok | tap::registry x2 (plugin WASM not built) |
| 16 | FAILED | ok | tap::registry x2 (plugin WASM not built) |
| 17 | ok | ok | tap::registry x2 (plugin WASM not built) |
| 18 | ok | ok | tap::registry x2 (plugin WASM not built) |
| 19 | ok | ok | tap::registry x2 (plugin WASM not built) |
| 20 | ok | FAILED | tap::registry x2 (plugin WASM not built) |

Both failures of the named test read the same way: nothing at all was
captured.

```
---- routes::comment::tests::a_failed_thread_is_logged_at_error_once_with_the_template_and_message stdout ----

thread 'routes::comment::tests::a_failed_thread_is_logged_at_error_once_with_the_template_and_message' (232646043) panicked at crates/kernel/src/routes/comment.rs:2501:9:
assertion `left == right` failed: logged once per template, log was:

  left: 0
 right: 1
```

The sibling's failure (run 20) is the same shape:

```
---- services::comment::tests::repeated_unreadable_comment_answers_warn_once stdout ----

thread 'services::comment::tests::repeated_unreadable_comment_answers_warn_once' (232673341) panicked at crates/kernel/src/services/comment.rs:454:9:
assertion `left == right` failed:
  left: 0
 right: 1
```

## Twenty runs of the test alone

Each run is `cargo test -p trovato-kernel --lib
routes::comment::tests::a_failed_thread_is_logged_at_error_once_with_the_template_and_message`.

The named test failed in **0 of 20** runs.

| Runs | Passed | Failed |
| --- | --- | --- |
| 20 | 20 | 0 |
