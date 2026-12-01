-- B419a: one audit row per tool invocation, on every surface, not gated on
-- the trovato_audit_log plugin (docs/design/tools.md §5).
CREATE TABLE tool_invocation (
    id UUID PRIMARY KEY,
    created BIGINT NOT NULL,
    tool TEXT NOT NULL,
    effect TEXT NOT NULL,
    channel TEXT NOT NULL,
    user_id UUID,
    -- B419c (not populated in this part): which credential made the call.
    credential_kind TEXT,
    credential_id UUID,
    oauth_client_id TEXT,
    input JSONB NOT NULL,
    outcome TEXT NOT NULL,
    -- B419b (not populated in this part): the proposal a write became, if any.
    proposal_id UUID,
    duration_ms BIGINT NOT NULL
);

CREATE INDEX idx_tool_invocation_created ON tool_invocation (created);
CREATE INDEX idx_tool_invocation_tool ON tool_invocation (tool);
CREATE INDEX idx_tool_invocation_user_id ON tool_invocation (user_id);
CREATE INDEX idx_tool_invocation_outcome ON tool_invocation (outcome);
