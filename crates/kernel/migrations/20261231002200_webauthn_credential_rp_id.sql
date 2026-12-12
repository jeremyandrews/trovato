-- The RP ID a passkey was registered under (B391).
--
-- A browser binds a passkey to the relying party id it was created under, so
-- after a site moves to a new domain the kernel has to tell which passkeys
-- belong to the old one. Until now nothing recorded it.
--
-- Expand step: `NOT NULL DEFAULT ''`. The empty string means "registered before
-- this column, RP ID not yet recorded". The previous release inserts rows
-- without the column and keeps working (it gets ''). The value to backfill
-- exists only in the running config (the host of SITE_URL, or WEBAUTHN_RP_ID),
-- which SQL cannot read, so the kernel replaces every '' with the active RP ID
-- on startup (`WebauthnCredential::backfill_rp_id`), idempotently.
ALTER TABLE webauthn_credentials
    ADD COLUMN IF NOT EXISTS rp_id TEXT NOT NULL DEFAULT '';

-- The startup backfill looks for unmarked rows on every start; this keeps that
-- lookup bounded once none remain. Only unmarked rows are indexed, so it is
-- empty after the first start.
CREATE INDEX IF NOT EXISTS idx_webauthn_credentials_rp_id_unset
    ON webauthn_credentials (id)
    WHERE rp_id = '';
