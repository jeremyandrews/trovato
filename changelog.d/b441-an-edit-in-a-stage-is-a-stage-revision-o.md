Editing a Live item while working in a stage now saves a revision of the same
item that only that stage sees, instead of a copy. Live keeps showing its
current revision until the stage is published; the publish makes the stage's
revision current on the same item, so the page keeps its id, address, menu
links, comments, files and translations, and Live never holds two rows for one
page. Until now a save while working in a stage changed the Live item at once,
and the only way to hold a change to a Live item in a stage was a copy: a
second item row on the stage, which a publish moved to Live beside the
original, so the address kept the old content and the new row had none of the
original's references.

Reading in a stage shows the stage's version of an item on the item page, the
edit form, the JSON item API, the admin content list and gathers (whose
filters and sorts still read Live, as for translations). Live item pages,
gathers and caches are unchanged: no join, no condition and no cache key were
added. The revision history and the moderation dashboard leave out a stage's
unpublished revisions and include the ones a publish made current. Search in
a stage shows Live results; a pending revision is never indexed.

A stage publish gains one step, `PublishRevision`. Conflicts for a stage
revision are decided by revision ids: Live modified when Live's current
revision is no longer the one the stage started from, cross stage when another
stage also has the item. Review lists each as a changed item, discard takes
`revision:{item id}`, and the publish record lists Live's revision before and
after. A stage that holds a pending revision cannot be deleted.

Two migrations: `item_revision.stage_id`, the `stage_item_revision` table and
the `stage_published_revision` record of what a publish made current, then a
data migration that turns every existing staged copy of a Live item
into a pending revision of the original, moving the stage's aliases and menu
links to the original's path, its comments to the original and its file
references with them, keeping its translations aside in
`stage_retired_copy_translation`, and dropping the copy. It prints what it
converted. A publish now refuses any copy left over (`staged_copy`), and any
two staged rows of one item, rather than moving them to Live. In a stage, an edit of a Live item cannot change its Live menu link
or comment settings, clearing its alias clears only the stage's alias, and its
translations are edited on Live. A save whose stage cannot be read fails
instead of landing on Live.
