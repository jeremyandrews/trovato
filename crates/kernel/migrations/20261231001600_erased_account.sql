-- Identifiers of deleted accounts, kept so a restored backup can be erased
-- again (`trovato user replay-erasures`). A bare id and the time of deletion,
-- nothing else. Pruned after ERASURE_LEDGER_RETENTION_DAYS.
CREATE TABLE erased_account (
    user_id UUID PRIMARY KEY,
    erased_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX erased_account_erased_at ON erased_account (erased_at);
