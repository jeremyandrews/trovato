Four more ways a change could pass CI and still turn `main` red, or hide a
failure, are closed (B371).

A change to only `KNOWN-ISSUES.md` or `docs/admin/inventory.md` skipped CI on
the pull request and on `main`, because the workflow ignores Markdown, yet
tests read both files. The workflow now ignores Markdown except those two,
and `scripts/ci-check-md-inputs.sh` fails when a test reads a Markdown file
that the trigger filters do not list.

A failing unit test hid the integration tests of the same shard. In Coverage,
the step's shell stopped at the first failure; in Test, every later step took
the default `success()` condition. Coverage now runs through
`scripts/ci-coverage-shard.sh`, which runs both parts and fails if either did,
and each step of the Test job after the plugin build runs on the outcome of
the setup step before it. The CI script tests check both.

A theme save wrote the default and admin themes as two statements. A failed
second write left half the new choice stored, and another server reading
between them saw a pair no one chose. Both are now written in one transaction.
`a_theme_save_stores_both_keys_together` holds the admin row locked and fails
when the default theme is visible before the save finishes. The theme race
test no longer gives a save half a second to finish: it waits for the save to
finish or to wait for the reload (`ThemeEngine::waiting_to_apply`), so without
the engine's lock it fails every time.

`scripts/ci-check-host-ports.sh` read only double-quoted short-form port
mappings, so a single-quoted one or a long-form `published:` port passed
unchecked. It reads both forms in any quoting, fails on a mapping it cannot
read, and checks Linux's whole ephemeral range, 32768 to 60999, rather than
everything from 32768 up.
