A stage publish can now be undone in one step. Every publish record keeps,
written in the publish's own transaction before its first write, what Live
held of each entry it wrote: the revision a changed item had, the revision a
new item was published at, and a whole copy of each deleted item (its
revisions, translations, and the alias and menu link rows its delete took)
and of each deleted alias or menu link. Each review group kind supplies its
own snapshot and restore functions, so a later kind adds a pair of functions
and never a record migration.

The undo never writes Live itself. It builds a generated stage, "Undo: <stage
label>, <publish time>", holding the inverse (a pending revision of the same
item carrying the old values, deletion records for what the publish created,
and the deleted rows with their original ids) and publishes it through the
one publish engine, so a Live edit made since the publish is a
`live_modified` conflict, skipped unless the editor chooses Overwrite. The
undo is recorded as a publish that undoes the original, which is marked
undone by it, and can itself be undone. Additive changes to the plan: an
item deletion may name the Live revision it was recorded against, and is
then judged by revision ids rather than by time, and is a conflict when it
would take an alias or menu link added to the item since; an alias or menu
link deletion may name the version of the row it was recorded against, and
a row edited in place since is a conflict of its own. The stage an undo is
prepared on can be published only by that undo, and only while it holds
what was built for it.

The result page and the stage's recent publishes offer *Undo this publish*,
which opens a confirm page saying in sentences what goes back and what
cannot (an item the publish changed that Live deleted since), with one *Undo
publish* button. Showing the page changes nothing; the button prepares the
undo and carries it out, or, when something needs a decision, comes back to
the page to ask it first. A restored menu link returns under its restored
parent, and a restored item with the references other items make to it. The same
undo is `trovato stage undo <publish-id> [--review] [--fingerprint <hex>]
[--overwrite <entity>]...`, `GET /api/v1/stage-publishes/{id}/undo-review`
and `POST /api/v1/stage-publishes/{id}/undo` (the tools
`undo_stage_publish_review` and `undo_stage_publish`). Publish records are
kept until an operator runs `trovato stage prune-publishes --older-than
<days>`; a revision removed by the retention policy is not restored, and
erasing an account removes what the records kept of its content. A
migration adds `undo`, `undoes`, `undone_by`, `undo_stage_id` and
`undo_stage_digest` to `stage_publish` and `base_revision_id` and
`base_version` to `stage_deletion`.
