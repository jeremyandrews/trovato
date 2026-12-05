CREATE TABLE data_export_job (
    id UUID PRIMARY KEY,
    user_id UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    tenant_id UUID,
    status TEXT NOT NULL DEFAULT 'queued'
        CHECK (status IN ('queued', 'running', 'ready', 'failed', 'expired')),
    requested_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    started_at TIMESTAMPTZ,
    finished_at TIMESTAMPTZ,
    expires_at TIMESTAMPTZ,
    parts JSONB NOT NULL DEFAULT '[]',
    missing BIGINT NOT NULL DEFAULT 0,
    error TEXT,
    attempts INTEGER NOT NULL DEFAULT 0
);
CREATE UNIQUE INDEX data_export_job_active ON data_export_job(user_id)
    WHERE status IN ('queued', 'running');
CREATE INDEX data_export_job_owner ON data_export_job(user_id, requested_at DESC);
