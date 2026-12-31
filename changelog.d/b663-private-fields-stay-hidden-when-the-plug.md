Private fields stay hidden when the plugin that guards them fails.

The kernel asks the plugins that implement `tap_field_access` which fields a viewer may
see, and took a missing answer for "no opinion", which means visible. A plugin that did
not load was not asked at all, and one that trapped or ran out of time was left out of
the count, so a broken or missing `.wasm` file, or a manifest the kernel refused, showed
every private field to every visitor and let any editor change it, with one line in the
log. Now an enabled plugin that guards fields and did not load hides every field of
every item from everyone but administrators, on each site that runs it, and one that
fails while answering, or says nothing readable, hides them for the rest of that request.
Titles still show. The rule
holds on item pages, the JSON API, gathers (which neither filter nor sort by a hidden
field then), search and its indexes, feeds, exports, translations, previews, AI context,
plugin calls and the edit form, whose save keeps what its author cannot see.

A server finds out at startup from the plugin's manifest, or from what it stored in the
new column `plugin_status.guards_fields` when the plugin last loaded, and a plugin
nothing is known of counts as a guard. A server that cannot store it for a plugin that
does guard fields does not start. It logs an error, shows a notice at the top of
the plugin page and marks the row; `trovato plugin list` says "enabled, failed to load"
of any plugin that fails, with the reason. Once the plugin is repaired and the server
restarted, the next cron run builds the static search index again with the text it left
out. While the plugin is missing that index is not served, and search runs on the server. A site where these plugins load and answer, or that has none, is as it was.
