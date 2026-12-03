Editing a Live item while working in a stage now saves a revision of the same
item that only that stage sees, instead of a copy. Live keeps showing its
current revision until the stage is published; the publish makes the stage's
revision current on the same item, so the page keeps its id, address, menu
links, comments, files and translations, and Live never holds two rows for one
page. Until now the edit made a second item row on the stage, which a publish
moved to Live beside the original: the address showed the old content and the
new row had none of the original's references.

Reading in a stage shows the stage's version of an item on the item page, the
edit form, the JSON item API, the admin content list and gathers (whose
filters and sorts still read Live, as for translations). Live reads are
unchanged: no join, no condition and no cache key were added. Search in a
stage shows Live results; a pending revision is never indexed.

A stage publish gains one step, `PublishRevision`. Conflicts for a stage
revision are decided by revision ids: Live modified when Live's current
revision is no longer the one the stage started from, cross stage when another
stage also has the item. Review lists each as a changed item, discard takes
`revision:{item id}`, and the publish record lists Live's revision before and
after. A stage that holds a pending revision cannot be deleted.

Two migrations: `item_revision.stage_id` and the `stage_item_revision` table,
then a data migration that turns every existing staged copy of a Live item
into a pending revision of the original, moving the stage's aliases and menu
links to the original's path, its comments to the original and its file
references with them, and dropping the copy. It prints what it converted. A
publish now refuses any copy left over (`staged_copy`) rather than moving it
to Live. In a stage, an edit of a Live item cannot change its Live menu link
or comment settings, and its translations are edited on Live.
