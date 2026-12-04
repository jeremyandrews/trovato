-- One store for every write a person has not yet applied (B419b).
--
-- The invoker (`tools::invoke`) turns a write or destructive call into a row
-- here unless the caller is a person in an interactive browser session. A
-- person applies or rejects it at /admin/proposals; applying runs the tool
-- again through the invoker as that person, on the stored input.
--
-- The AI Assistant's proposals live here too: `conversation_id`, `scope` and
-- `scope_id` are set only for those, and the tool is then a plugin's Assistant
-- tool rather than a registry tool.
--
-- Timestamps are epoch seconds in BIGINT, as everywhere else in this schema.

CREATE TABLE tool_proposal (
    id               UUID PRIMARY KEY,
    tool             TEXT NOT NULL,
    input            JSONB NOT NULL,
    user_id          UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    credential_id    UUID,
    credential_kind  TEXT NOT NULL,
    channel          TEXT NOT NULL,
    summary          TEXT NOT NULL,
    details          JSONB NOT NULL DEFAULT '{}',
    effect           TEXT NOT NULL,
    state            TEXT NOT NULL DEFAULT 'proposed',
    outcome          TEXT,
    created          BIGINT NOT NULL,
    decided_by       UUID,
    decided_at       BIGINT,
    expires          BIGINT NOT NULL,
    -- Set while one apply is running, so a second cannot run the same write.
    claimed_at       BIGINT,
    conversation_id  UUID REFERENCES ai_conversation(id) ON DELETE CASCADE,
    scope            TEXT,
    scope_id         TEXT,
    CONSTRAINT tool_proposal_state_ck
        CHECK (state IN ('proposed', 'applied', 'rejected', 'expired'))
);

CREATE INDEX tool_proposal_state_idx ON tool_proposal (state, created DESC);
CREATE INDEX tool_proposal_user_idx ON tool_proposal (user_id, created DESC);
-- The expiry sweep reads only open proposals, by when they expire.
CREATE INDEX tool_proposal_open_expires_idx ON tool_proposal (expires)
    WHERE state = 'proposed';
CREATE INDEX tool_proposal_conversation_idx ON tool_proposal (conversation_id)
    WHERE conversation_id IS NOT NULL;

-- Carry the Assistant's proposals over. `discarded` and `failed` are both
-- `rejected` here (a failed one keeps its message as the outcome). The old
-- table stays for one release (expand, then contract) and is not written to.
INSERT INTO tool_proposal
    (id, tool, input, user_id, credential_kind, channel, summary, details, effect,
     state, outcome, created, decided_by, decided_at, expires,
     conversation_id, scope, scope_id)
SELECT p.id, p.tool, p.arguments, p.user_id, 'session', 'assistant', p.description,
       jsonb_build_object('model', p.model, 'risk', p.risk, 'scope', p.scope,
                          'scope_id', p.scope_id),
       CASE WHEN p.risk = 'high' THEN 'destructive' ELSE 'write' END,
       CASE p.status WHEN 'proposed' THEN 'proposed'
                     WHEN 'applied' THEN 'applied'
                     ELSE 'rejected' END,
       p.result, p.created, p.resolved_by, p.resolved,
       p.created + 7 * 86400, p.conversation_id, p.scope, p.scope_id
FROM ai_proposal p
JOIN users u ON u.id = p.user_id
ON CONFLICT (id) DO NOTHING;
