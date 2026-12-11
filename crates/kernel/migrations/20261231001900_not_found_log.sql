-- The 404 log (B306): every address a visitor requested that the site could
-- not find, aggregated per blog, path and language so a crawl of thousands of
-- distinct broken links costs one row each rather than one per hit.
--
-- No IP address, user id, user agent or query string: this is a report for
-- fixing broken links, not a visitor log.
--
-- `tenant_id` keeps one blog's paths and referrers out of another blog's
-- report in `host` tenancy mode; on a single site it is always the default
-- tenant, the same value the `redirect` table's rows carry.
CREATE TABLE IF NOT EXISTS not_found_log (
    tenant_id UUID NOT NULL DEFAULT '0193a5a0-0001-7000-8000-000000000001',
    path VARCHAR(2048) NOT NULL,
    language VARCHAR(12) NOT NULL,
    referrer VARCHAR(2048),
    hits BIGINT NOT NULL DEFAULT 1,
    first_seen BIGINT NOT NULL,
    last_seen BIGINT NOT NULL,
    PRIMARY KEY (tenant_id, path, language)
);

CREATE INDEX IF NOT EXISTS idx_not_found_log_hits ON not_found_log (hits);
CREATE INDEX IF NOT EXISTS idx_not_found_log_last_seen ON not_found_log (last_seen);
