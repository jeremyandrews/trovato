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
undone by it, and can itself be undone. One additive change to the plan:
a deletion may name the Live revision it was recorded against, and is then
judged by revision ids rather than by time.

The result page and the stage's recent publishes offer *Undo this publish*,
which opens a confirm page saying in sentences what goes back, with one
*Undo publish* button, or the conflicts first when there are any. The same
undo is `trovato stage undo <publish-id> [--review] [--fingerprint <hex>]
[--overwrite <entity>]...`, `GET /api/v1/stage-publishes/{id}/undo-review`
and `POST /api/v1/stage-publishes/{id}/undo` (the tools
`undo_stage_publish_review` and `undo_stage_publish`). Publish records are
kept until an operator runs `trovato stage prune-publishes --older-than
<days>`. A migration adds `undo`, `undoes`, `undone_by` and `undo_stage_id`
to `stage_publish` and `base_revision_id` to `stage_deletion`.
