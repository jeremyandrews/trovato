-- OAuth 2.1 for the MCP server (B419g): the clients that registered
-- themselves, what each person consented to, and the token families issued
-- under a consent.
-- Forward-only migration; no rollback.
--
-- `oauth_client` stays the table of clients an administrator configured: it is
-- exported as site configuration, and none of these rows may be.

CREATE TABLE IF NOT EXISTS oauth_registered_client (
    id UUID PRIMARY KEY,
    tenant_id UUID NOT NULL REFERENCES tenant(id) ON DELETE CASCADE,
    -- What the client sends: a random id for a client registered by
    -- `/oauth/register`, the document's own URL for one known by its document.
    client_id TEXT NOT NULL,
    kind TEXT NOT NULL CHECK (kind IN ('dynamic', 'metadata_document')),
    -- What the client calls itself. Nobody checked it.
    name TEXT NOT NULL,
    redirect_uris JSONB NOT NULL,
    created BIGINT NOT NULL,
    last_used BIGINT NOT NULL,
    -- When a metadata document must be fetched again; null for `dynamic`.
    fetch_after BIGINT,
    -- When an administrator revoked it. The row stays so that a document's
    -- client cannot come back by being fetched again.
    revoked BIGINT,
    UNIQUE (tenant_id, client_id)
);

-- The administrator's list, newest use first, and the sweep of unused clients.
CREATE INDEX IF NOT EXISTS idx_oauth_registered_client_used
    ON oauth_registered_client (tenant_id, last_used DESC, id DESC);
CREATE INDEX IF NOT EXISTS idx_oauth_registered_client_unused
    ON oauth_registered_client (last_used) WHERE revoked IS NULL;

CREATE TABLE IF NOT EXISTS oauth_consent (
    id UUID PRIMARY KEY,
    tenant_id UUID NOT NULL REFERENCES tenant(id) ON DELETE CASCADE,
    user_id UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    client_id TEXT NOT NULL,
    -- The scope the person gave, and the widest one the client had asked for
    -- when they gave it: asking for more than that is a new question.
    scope TEXT NOT NULL,
    requested TEXT NOT NULL,
    redirect_uri TEXT NOT NULL,
    created BIGINT NOT NULL,
    changed BIGINT NOT NULL,
    UNIQUE (user_id, tenant_id, client_id)
);
CREATE INDEX IF NOT EXISTS idx_oauth_consent_client
    ON oauth_consent (tenant_id, client_id);

-- One sign in of one client: every token descended from one authorization
-- code. Deleting the row ends all of them at once.
CREATE TABLE IF NOT EXISTS oauth_token_family (
    id UUID PRIMARY KEY,
    consent_id UUID NOT NULL REFERENCES oauth_consent(id) ON DELETE CASCADE,
    scope TEXT NOT NULL,
    -- The one refresh token of the family that has not been used.
    refresh_id UUID NOT NULL,
    created BIGINT NOT NULL,
    expires BIGINT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_oauth_token_family_consent
    ON oauth_token_family (consent_id);
CREATE INDEX IF NOT EXISTS idx_oauth_token_family_expires
    ON oauth_token_family (expires);
