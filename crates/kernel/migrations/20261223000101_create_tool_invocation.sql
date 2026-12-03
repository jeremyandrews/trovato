-- One row per tool invocation (B419a): the kernel's own record of what was
-- asked of the site, by whom, through which surface and credential, and how it
-- ended. Not gated on the audit log plugin. Sensitive input values are
-- replaced by "[redacted]" before the row is written. No foreign keys: the
-- record outlives the user, the token and the proposal it names.
CREATE TABLE tool_invocation (
    id UUID PRIMARY KEY,
    created BIGINT NOT NULL,
    tool TEXT NOT NULL,
    effect TEXT NOT NULL,
    channel TEXT NOT NULL,
    user_id UUID,
    credential_id UUID,
    credential_kind TEXT NOT NULL,
    oauth_client_id TEXT,
    input JSONB NOT NULL DEFAULT '{}'::jsonb,
    outcome TEXT NOT NULL,
    proposal_id UUID,
    duration_ms BIGINT NOT NULL DEFAULT 0
);

CREATE INDEX idx_tool_invocation_created ON tool_invocation (created DESC, id);
CREATE INDEX idx_tool_invocation_tool ON tool_invocation (tool, created DESC);
CREATE INDEX idx_tool_invocation_user ON tool_invocation (user_id, created DESC);
