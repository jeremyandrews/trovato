-- B432: undo a whole stage publish.
--
-- `stage_publish.undo` keeps, for every entry the publish wrote, what Live
-- held before it, as each stage review group kind snapshots it
-- (`GroupKind::snapshot_before`): `[{kind, key, before}]`, written in the
-- publish's own transaction before its first write. A replaced item keeps
-- its Live revision id (revisions are kept); a deleted item keeps a full
-- copy of its row, revisions and translations, and the Live aliases and menu
-- links its delete took; a deleted alias or menu link keeps its row.
--
-- `undoes` names the publish an undo reversed, `undone_by` the undo that
-- reversed this one, and `undo_stage_id` the generated stage holding the
-- inverse while it waits to be published. None has a foreign key: a record
-- outlives the stage and the records it names, until an operator prunes it
-- (`trovato stage prune-publishes`).
--
-- `stage_deletion.base_revision_id` is the Live revision a deletion was
-- recorded against, when it knows it: an undo deleting an item its publish
-- created. The publish then judges a later Live edit by revision ids, as it
-- judges a pending revision's, rather than by time.
--
-- Expand only: the previous release reads none of these columns and writes
-- their defaults. No index on `finished`: pruning is a rare operator command
-- over a small table, and building one would block the table's writes.
ALTER TABLE stage_publish ADD COLUMN IF NOT EXISTS undo JSONB NOT NULL DEFAULT '[]'::jsonb;
ALTER TABLE stage_publish ADD COLUMN IF NOT EXISTS undoes UUID;
ALTER TABLE stage_publish ADD COLUMN IF NOT EXISTS undone_by UUID;
ALTER TABLE stage_publish ADD COLUMN IF NOT EXISTS undo_stage_id UUID;
ALTER TABLE stage_deletion ADD COLUMN IF NOT EXISTS base_revision_id UUID;
