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
-- To reverse: DROP the five indexes, the column and `background_turn`.
CREATE TABLE IF NOT EXISTS background_turn (
    resource TEXT PRIMARY KEY,
    cursor   UUID NOT NULL,
    updated  TIMESTAMPTZ NOT NULL DEFAULT now()
);

ALTER TABLE scheduled_timer
    ADD COLUMN IF NOT EXISTS tenant_id UUID NULL REFERENCES tenant(id) ON DELETE CASCADE;

-- The plugin queue, per blog: the blog key (a network job is the nil key), then
-- the order a blog's own rows are claimed in.
CREATE INDEX IF NOT EXISTS idx_plugin_queue_blog_claim
    ON plugin_queue (plugin_name, queue_name,
                     (COALESCE(tenant_id, '00000000-0000-0000-0000-000000000000'::uuid)),
                     priority DESC, created_at)
    WHERE status IN ('ready', 'claimed');

-- Timers: one index serves both a due timer and a lease that ran out, ordered
-- by blog then by when each falls due.
CREATE INDEX IF NOT EXISTS scheduled_timer_blog_due
    ON scheduled_timer ((COALESCE(tenant_id, '00000000-0000-0000-0000-000000000000'::uuid)),
                        (CASE WHEN status = 'running' THEN claimed_until ELSE run_at END))
    WHERE status IN ('scheduled', 'running');

CREATE INDEX IF NOT EXISTS mail_outbox_blog_due
    ON mail_outbox (tenant_id, priority, next_attempt_at, id)
    WHERE status IN ('queued', 'sending');

CREATE INDEX IF NOT EXISTS message_outbox_blog_due
    ON message_outbox (tenant_id, next_attempt_at, id)
    WHERE status IN ('queued', 'sending');

-- The blog whose import started longest ago goes next.
CREATE INDEX IF NOT EXISTS import_job_tenant_started
    ON import_job (tenant_id, started);
