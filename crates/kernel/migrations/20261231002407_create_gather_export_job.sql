-- Background exports of a stored gather (BG11 part 15).
--
-- One row per export: who asked, on which blog, how far the keyset cursor has
-- got and the private file parts written so far. The batch tracker in Redis
-- shows progress; this row is what survives a restart (it lives 24 hours after
-- the export finishes, the tracker's own record only 24 hours from its last
-- write). Additive: nothing existing reads it.
CREATE TABLE gather_export_job (
    id UUID PRIMARY KEY,
    -- The Redis batch record that reports this export's progress.
    batch_id UUID NOT NULL,
    -- NULL once the requester's account is deleted: the row stays so that the
    -- sweep can still delete the parts, and nobody can download them.
    owner_id UUID REFERENCES users(id) ON DELETE SET NULL,
    -- The blog the request came from; NULL outside `host` mode.
    tenant_id UUID,
    -- Whether the request came on the network host rather than a blog's own.
    network_host BOOLEAN NOT NULL DEFAULT false,
    query_id TEXT NOT NULL,
    status TEXT NOT NULL DEFAULT 'queued'
        CHECK (status IN ('queued', 'running', 'ready', 'failed', 'cancelled', 'expired')),
    -- The last item id read: the next window starts after it.
    cursor UUID,
    -- The part the next job writes; a job for any other part is a duplicate.
    next_part INTEGER NOT NULL DEFAULT 0,
    rows BIGINT NOT NULL DEFAULT 0,
    skipped BIGINT NOT NULL DEFAULT 0,
    -- [{"uri": ..., "rows": ..., "skipped": ..., "bytes": ...}, ...] in order.
    parts JSONB NOT NULL DEFAULT '[]',
    created TIMESTAMPTZ NOT NULL DEFAULT now(),
    finished_at TIMESTAMPTZ,
    expires_at TIMESTAMPTZ,
    -- Set when a download started, so two downloads cannot run at once.
    download_started_at TIMESTAMPTZ,
    downloaded_at TIMESTAMPTZ,
    error TEXT
);

-- One active export per requester per blog.
CREATE UNIQUE INDEX gather_export_job_active
    ON gather_export_job (owner_id, COALESCE(tenant_id, '00000000-0000-0000-0000-000000000000'::uuid))
    WHERE status IN ('queued', 'running');

-- The expiry sweep: exports that still hold parts, oldest expiry first.
CREATE INDEX gather_export_job_sweep
    ON gather_export_job (expires_at)
    WHERE parts <> '[]'::jsonb;
