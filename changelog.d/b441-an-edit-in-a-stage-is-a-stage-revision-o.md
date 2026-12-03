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
converted. A migration before it sets aside the copies it must not convert:
a copy its own stage deletes is removed rather than made a pending revision,
and a copy of another tenant's item (only imported data holds one) stays its
own item. A stage that still holds a copy, or two staged rows of one item,
publishes nothing until the copy is discarded (`staged_copy`).

In a stage, an edit of a Live item cannot change its Live menu link or comment
settings, and one that would change its promotion, sticky placement, author or
authored on time is refused, since a revision does not hold them; clearing its
alias clears only the stage's alias, and its translations are edited on Live.
An item of another stage edited from a stage saves on its own stage. A save
whose stage cannot be read fails, and one whose stage was deleted or that the
account may no longer use is refused, instead of landing on Live. Publishes
run one at a time, so two that share an item cannot deadlock; review names the
author and time of the same edit; and the latest revision of an item is read
through a new partial index, `item_revision_live_latest`, at a cost that does
not grow with its history.
