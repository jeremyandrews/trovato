Admin forms for items now run through the tool invoker, and a guard keeps the
rest honest.

The content forms (create, edit, delete, clone, revert, revision delete and
the bulk actions) call the tool invoker as the signed in person, so each leaves
the same audit row as the tool, with channel `form`. Six new tools reach the
same operations: `item_publish`, `item_unpublish`, `item_revert`,
`item_revision_delete`, `item_clone` and `item_bulk`. `docs/design/tools-coverage.md`
lists every state changing route against its tool, and `tools_coverage_test`
fails when a handler changes state without the invoker unless it is
allowlisted with a reason or on a `pending` list that may only shrink.
See [UPGRADING.md](UPGRADING.md) for the `item_create` permission change.
