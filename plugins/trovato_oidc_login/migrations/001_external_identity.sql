CREATE TABLE IF NOT EXISTS external_identity (
    id uuid NOT NULL UNIQUE DEFAULT gen_random_uuid(),
    refresh_ciphertext bytea,
    tenant_id uuid NOT NULL,
    provider text NOT NULL,
    issuer text NOT NULL,
    subject text NOT NULL,
    user_id uuid NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    PRIMARY KEY (tenant_id, provider, issuer, subject)
);
CREATE INDEX IF NOT EXISTS external_identity_user ON external_identity(tenant_id, user_id);
