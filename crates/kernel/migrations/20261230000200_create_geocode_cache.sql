-- Geocoding cache (B320, docs/design/slots.md, the `geo.geocode` slot).
--
-- One row per distinct lookup: `key_hash` is the SHA-256 (hex) of the
-- normalised address, the country bias and the language, so the same address
-- asked the same way never reaches the vendor twice while the row lives.
-- `answer` is the provider's answer as the slot contract states it (`found` or
-- `not_found`; failures are never cached) and `provider` names who gave it.
-- Rows expire (`GEOCODE_CACHE_DAYS`, 30 days; `not_found` one day) and an
-- expired row is ignored by every read and replaced by the next write.
--
-- The address itself is not stored, only its hash, and the label the provider
-- returned. Expand only: a new table nothing else reads, so the previous
-- release ignores it.

CREATE TABLE IF NOT EXISTS geocode_cache (
    key_hash TEXT PRIMARY KEY,
    provider TEXT NOT NULL,
    answer JSONB NOT NULL,
    created_at BIGINT NOT NULL,
    expires_at BIGINT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_geocode_cache_expires ON geocode_cache (expires_at);
