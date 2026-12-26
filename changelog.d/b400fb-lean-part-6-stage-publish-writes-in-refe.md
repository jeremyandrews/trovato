Skipping a URL alias or menu link when publishing a stage, or undoing a
publish, now always keeps it. When the same stage also deleted the item it led
to, the row was deleted with the item even though the editor had chosen Skip and
the review page said "Skip keeps the Live URL alias". The usual way to meet it
was an undo: publish a new page with an alias, edit the alias on Live, then undo
the publish with Overwrite for the page and Skip, the default, for the alias.

The cause was in the publish plan. Deleting an item removes every alias and menu
link that leads to it, so that none is left leading nowhere, and the function that
lists them left out the staged rows a resolution skips but never looked at
whether a Live row was skipped. Two promises, "Skip keeps it" and "nothing is
left dangling", then met on one row, and the second won silently. Now the item's
deletion is held back with the skipped row, whether or not the item itself was
overwritten, and everything that depends on the item is held with it. If the
kept menu link goes through one of the item's aliases, that alias stays too. The
review page, the undo page, the command line and the API say which alias or menu
link the item is kept for, under the new conflict code `needed_by_skipped`.
Choose Overwrite for both to delete them together.
