-- Hosted tenancy part 4: background jobs and settings revisions per blog.
--
-- A queued job remembers the blog it was enqueued from, and runs on it. NULL
-- is a network wide job, what every job was before, so rows already queued
-- (and rows an older binary still inserts during a rolling deploy) run as
-- they always did. Deleting a blog deletes its queued jobs.
ALTER TABLE plugin_queue
    ADD COLUMN IF NOT EXISTS tenant_id UUID NULL
    REFERENCES tenant(id) ON DELETE CASCADE;

-- A settings revision belongs to a blog; every existing row is the default
-- tenant's, which is where the column default puts an older binary's writes.
ALTER TABLE config_revision
    ADD COLUMN IF NOT EXISTS tenant_id UUID NOT NULL
    DEFAULT '0193a5a0-0001-7000-8000-000000000001'
    REFERENCES tenant(id);
