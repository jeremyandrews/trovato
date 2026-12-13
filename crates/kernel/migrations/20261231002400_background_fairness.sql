-- One blog cannot starve another in the background (BG66b).
--
-- A fair claim visits the blogs that have ready rows in turn, so it needs two
-- things the claims did not have: a place every server reads the turn from,
-- and an index that finds "the next blog after this one with ready work"
-- without reading a blog's whole backlog.
--
-- `background_turn` holds one row per claimed resource (a plugin queue, the
-- timers, the mail outbox, the message outbox): the blog the last claim ended
-- on. The claim reads and advances it in the same statement. Only a `host`
-- mode install writes it.
--
-- `scheduled_timer.tenant_id` is the blog that set the timer, `NULL` for the
-- network (what every timer was, and what the previous release still writes).
-- Its unique key `(owner, name)` stays for now: the previous release's
-- `ON CONFLICT (owner, name)` needs it, so two blogs cannot yet hold a timer
-- of one name. The key becomes `(tenant_id, owner, name)` in a later release.
--
-- Every statement adds; the previous release ignores all of it.
--
-- To reverse: DROP the five indexes (the files after this one), the column and `background_turn`.
CREATE TABLE IF NOT EXISTS background_turn (
    resource TEXT PRIMARY KEY,
    cursor   UUID NOT NULL,
    updated  TIMESTAMPTZ NOT NULL DEFAULT now()
);

ALTER TABLE scheduled_timer
    ADD COLUMN IF NOT EXISTS tenant_id UUID NULL REFERENCES tenant(id) ON DELETE CASCADE;

-- The indexes a fair claim reads are in the files after this one, each built
-- concurrently (20261231002401 to 20261231002405).
