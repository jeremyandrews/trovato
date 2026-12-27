-- AI provider keys stored encrypted (B607). One row per provider of one site.
--
-- `sealed` is never the plain key: `crate::secret_box::SecretBox` seals it
-- with the site, the provider id and the origin (scheme, host and port) of the
-- provider's address as associated data, so a row moved to another site or
-- provider, or a provider pointed at another server, cannot be opened.
-- `last_four` is what the admin screen shows, empty for a key too short to
-- show any of. `sealed_with` names which ENCRYPTION_KEY sealed the row and
-- says nothing about that key.
--
-- The provider itself stays in `site_config` under `ai_providers`. The key is
-- in a table of its own so that no settings export, revision or bulk read of
-- settings can carry it.
CREATE TABLE ai_provider_key (
    tenant_id UUID NOT NULL REFERENCES tenant(id) ON DELETE CASCADE,
    provider_id TEXT NOT NULL,
    sealed BYTEA NOT NULL,
    last_four TEXT NOT NULL DEFAULT '',
    sealed_with TEXT NOT NULL,
    set_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    PRIMARY KEY (tenant_id, provider_id)
);
