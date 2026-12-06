-- Retention is enforced by cron: an item is deleted `retention_days` after its
-- `created` time, and a past revision `retention_days` after it was made.
-- NULL is never touched. These partial indexes hold only rows that opted in,
-- so a site that sets none carries empty indexes and the task reads nothing.
CREATE INDEX item_retention_expiry
    ON item ((created + retention_days::bigint * 86400))
    WHERE retention_days IS NOT NULL;

CREATE INDEX item_revision_retention_expiry
    ON item_revision ((created + retention_days::bigint * 86400))
    WHERE retention_days IS NOT NULL;

-- Identifiers of deleted accounts, kept so a restored backup can be erased
-- again (`trovato user replay-erasures`). A bare id and the time of deletion,
-- nothing else. Pruned after ERASURE_LEDGER_RETENTION_DAYS.
CREATE TABLE erased_account (
    user_id UUID PRIMARY KEY,
    erased_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX erased_account_erased_at ON erased_account (erased_at);
