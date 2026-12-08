-- Import jobs: `trovato import` handed to the running server (B458).
--
-- The command stores the file as a private upload and queues a row here; a
-- running server claims it, runs the import inside its own process in the
-- job's tenant scope, and records the result (`crates/kernel/src/import/job.rs`,
-- `docs/design/import.md`, "Imports run inside the server").
--
-- A new table only, so the previous release (which never reads it) keeps
-- working. Timestamps are epoch seconds in BIGINT, as everywhere else in this
-- schema.

CREATE TABLE import_job (
    id          UUID PRIMARY KEY,
    tenant_id   UUID NOT NULL REFERENCES tenant(id) ON DELETE CASCADE,
    -- The file's name as the command was given it, for messages.
    source      TEXT NOT NULL,
    -- The private upload in the site's file storage.
    file_uri    TEXT NOT NULL,
    dry_run     BOOLEAN NOT NULL,
    state       TEXT NOT NULL DEFAULT 'queued'
                CHECK (state IN ('queued', 'running', 'succeeded', 'failed')),
    -- The last line read, while running.
    progress    BIGINT NOT NULL DEFAULT 0,
    -- The counts and notes the command prints, once succeeded.
    report      JSONB,
    error       TEXT,
    error_line  BIGINT,
    -- The server process that claimed it (host, process id, random part).
    claimed_by  TEXT,
    created     BIGINT NOT NULL,
    started     BIGINT,
    -- Renewed every few seconds by the claiming server while it runs; a stale
    -- one means that server stopped.
    heartbeat   BIGINT,
    -- Set once the result is recorded, after the upload was removed or
    -- tried; until then the tenant's next job waits.
    finished    BIGINT,
    -- Whether the upload is gone. A removal that failed is tried again by
    -- the abandoned job sweep.
    upload_removed BOOLEAN NOT NULL DEFAULT false
);

-- At most one running import per tenant, across every server.
CREATE UNIQUE INDEX import_job_one_running_per_tenant
    ON import_job (tenant_id) WHERE state = 'running';

-- The queue, oldest first.
CREATE INDEX import_job_queued ON import_job (created, id) WHERE state = 'queued';

-- Jobs still owing a result, for the abandoned job sweep.
CREATE INDEX import_job_unfinished ON import_job (heartbeat) WHERE finished IS NULL;

-- Finished jobs whose upload is still to be removed.
CREATE INDEX import_job_upload_left ON import_job (finished)
    WHERE finished IS NOT NULL AND NOT upload_removed;
