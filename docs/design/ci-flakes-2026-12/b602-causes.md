# B602: why `admin_i18n_test` depended on shard order

## The leaker

`text_translate_slot_test::the_ai_switch_hides_the_built_in_action_and_stops_the_call`
turns the AI switch's `generation` feature off and on again through
`AiProviderService::set_ai_off`. Each change writes one `system_log` row
(`services::ai_switch`, `write`): level `warn`, type `ai_switch`, message
"AI switch changed", and a context of

```json
{"level": "feature", "feature": "generation", "off": true,
 "changed_by": "b319 test", "changed_at": 1765000000, "reason": "switch test",
 "emergency_off": false, "features_off": "generation"}
```

Until #607 (B597b) the test did not remove them, so every run left two rows.
The other targets that turn the switch (`ai_switch_admin_test`,
`ai_send_path_test`) remove theirs with `defer_cleanup`; `cluster_test`
removes its own inline and runs only in the cluster job.

## Why the rows broke the reader

`admin_i18n_test` renders every admin page in marker mode, where Tera's escape
function wraps each printed value in data markers and `t` wraps each
translated string; any letter left outside both is reported. The site log
template printed a context pair as `{{ key }}={{ value }}`.

Tera calls the escape function only on a string
(`tera-1.20.1/src/renderer/processor.rs`, `eval_expression`: "Checks if it's a
string and we need to escape it"). Every other kind is written by
`ValueRender` as it is: a boolean as `true`, a number as its digits, an array
as `[a, b]` with its strings unescaped, an object as `[object]`. The kernel's
own log rows hold strings only (`LogRecord::context` is a string map), but the
AI switch's hold booleans and a number. So `off=true` and `emergency_off=false`
reached the page with the value outside every marker, and the crawl reported
`=false` and `=true`, the key being marked and the `=` holding no letter.

That is also a real, if unreached, gap for people: a context value that is a
list goes out unescaped. No writer stores one today.

`admin_i18n_test` sorts before `text_translate_slot_test`, so in pass 1 the
log held no such row and the test passed; in pass 2 it read pass 1's rows. Any
partition that put both targets in one shard failed in pass 2, and `main`'s
partition did not.

## Proof

The forcing run is the script in `b602-before.md`, with its results there and
in `b602-after.md`: leaker then reader, on one database, 20 times. With the
leaker as it ran in CI and `main`'s template the reader failed 20 of 20 with
the CI message; with the fix it passed 20 of 20 while the same leaker still
left its two rows each time.

The fix is pinned by a test of its own,
`admin_i18n_test::the_site_log_prints_every_context_value_as_escaped_data`,
which writes a row shaped like the switch's (plus a list holding markup and an
object) and reads the log filtered to it. With the template reverted
(`TEMPLATES_DIR` pointed at a copy of `main`'s templates, the same binary):

```
test the_site_log_prints_every_context_value_as_escaped_data ... FAILED
panicked at crates/kernel/tests/admin_i18n_test.rs:427:9:
the site log prints text that never passed through t(): ["=false", "=[object]", "=true", "b602"]
```

(`b602` is the text of the unescaped `<em>b602</em>`.) With the fix it passes.

## The fix

The kernel: `templates/admin/reports/log.html` prints a value that is not a
string through `json_encode`, which returns a string and so is escaped and
marked, as `templates/admin/reports/audit.html` already did for the audit
log's details. A boolean or a number reads exactly as before
(`emergency_off=false`), and a null (the switch stores `"feature": null` for
an emergency change) still prints nothing, as Tera printed it; a list or an
object, which nothing writes, now reads as JSON, escaped. The review caught
that a first version printed the null as `null`; the regression test now
writes one and asserts it prints nothing.

The reader: `admin_i18n_test` no longer reads the whole site log. A new
module of the test targets that use it, `site_log_rows`
(`crates/kernel/tests/site_log_rows/mod.rs`), gives a test a marker of its own, writes its rows with the marker in each
message and registers their removal in the same call, and gives the log page
filtered to the marker. The admin crawl writes one switch-shaped row and reads
the log filtered to it, the first time the crawl meets the log's address
shape. It checks the page around that one row: the filter and sort forms, the
table, and a context holding strings, booleans, a number and a null. A list
and an object in a context are covered by
`the_site_log_prints_every_context_value_as_escaped_data`; the pager (more
than 50 rows) and the unfiltered empty state are not crawled, and were only
reached before when other targets' rows happened to fill or empty the log.

The sibling: `admin_reports_test::the_log_screen_lists_and_filters_entries`
read the unfiltered first page and expected its rows on it, which any 50 rows
written after them by a neighbour would push off. It uses the same helper.
The other tests that open `/admin/reports/log` check its status or its
structure, never which rows it lists (`admin_lists_structure_test` already
filters to its own tag), and need nothing: `admin_lists_sort_test`,
`admin_anatomy_test`, `form_pipeline_test`, `delegated_admin_access_test`,
`token_scopes_test`, `tenant_isolation_test`, `performance_test`,
`admin_search_test`, `admin_dashboard_test` (the dashboard's error panel shows
the newest errors, and its rows are written last).

One more cleanup in `admin_i18n_test`: it deleted its accounts with
`name LIKE 'prefix-%'` at the end of each test, only when the test passed, and
across every copy of the test running at once. The flake gate runs two copies
together, and one copy's delete would sign the other out mid crawl. Each test
now registers the deletion of its own account by exact name with
`defer_cleanup` where it creates it.

The helper is a module of the two targets (`mod site_log_rows;`), not a part
of `crates/kernel-test-common`: the flake gate treats a change to the shared
fixture as a change to every target that uses any name it reaches, and a first
version there selected 447 targets. As a target's own module it selects the
two targets that include it.

## A neighbour the flake gate found

Changing `admin_reports_test` makes the flake gate run all of that target in
two processes at once. Its first CI run (49193772831) failed
`admin_reports_test::the_queue_runner_is_set_on_the_cron_report` in run 1,
lane B: the test saves the `queue_runner` site setting, one row for the whole
site, and asserts what it reads back, so two copies saved over each other
(`(true, 17)` against the other copy's value). Only one such row can exist,
so the test now takes `common::hold_across_processes(&app.db, "queue_runner")`
before it registers the cleanup that restores the row; the other copy waits
until the row is back. `zz_operator_cli_test` saves the same setting in a
database of its own and needs no lock.

## What a filled database showed

`admin_i18n_test` run against a database the full suite had filled once
failed in its front-end crawl, not the admin one: nine page types printed
"Replying to comment" and "Cancel" outside every marker. They were items
`language_navigation_test` had left behind, with main menu links pointing at
them (`/docs-<id>`, `/gnav-<id>`, `/tr-<id>`), and a type with comments open.
That target removes its items at the end of each test, so a run that fails
leaves them; here they came from a failed run. Signed in, such an item shows
the inline comment form, whose reply bar `routes::comment::build_comment_form`
wrote in English as raw markup: a real gap, which any reader of a site in
another language sees, reached by the crawl only through someone else's
leftovers. The words now go through `crate::i18n::html`, as the login form's
"Forgot password?" does, and so does the comment page's Cancel link beside it.
`admin_i18n_test::the_comment_reply_bar_is_translated` makes an item of its
own with comments open and checks the page; without the kernel change it fails
with `left: ["Replying to comment", "Cancel"]`. After the change the whole
target passes on the same filled database (578 items, 2,036 accounts).

`language_navigation_test`'s cleanup on success only is left as a follow up:
it is another target's leak on failure, and with the reply bar translated its
leftovers no longer fail this test.
