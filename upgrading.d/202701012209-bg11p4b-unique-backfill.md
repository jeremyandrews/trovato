## A field in use can be made unique: two new tables, nothing to do

`"constraints": {"unique": true}` is now taken on a field that already holds
values. The values are checked in the background by cron, and the setting is
stored when no two items have the same one. The migration adds the tables
`item_unique_check` and `item_unique_duplicate`, a column to `item_unique`, and
replaces the trigger function that guards the setting. Nothing is checked until
you ask for it.

With several servers, turn `unique` on for a field in use only after every one
of them runs this release. That goes for configuration files and for plugins
that declare it too. A server of the previous release saves items without
claiming their values while a check runs. The check can then end with two items
that have the same value, and the field says it is unique though it is not. If
it was turned on before every server was upgraded, turn it off and on again
afterwards: that checks every value anew.

Before you go back to the previous release, cancel the checks that run or found
duplicates, on the field's page. A field that is already unique is enforced by
the previous release as before. It refuses to turn `unique` on for a field that
holds values, as it always did.

A configuration file or a plugin that turns `unique` on for a field in use was
refused before and now succeeds: the rest is stored and a check starts. See
[docs/admin/field-rules.md](docs/admin/field-rules.md#no-two-items-may-have-the-same-value).
