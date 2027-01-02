-- BG15w: the kernel owns the `redirect` table. Until now only the
-- `trovato_redirects` plugin made it (its 001 and 004), while the kernel's
-- redirect service, middleware, admin screens and importer read and wrote it,
-- and the importer refused a site where the plugin had never run. The table
-- is made here when it is absent, in the plugin's shape and under the
-- plugin's constraint name, so the plugin's own migrations find it already
-- there and change nothing (its 004 adds the constraint only when it is
-- missing). Redirects are still served only while the plugin is enabled.
--
-- The columns the later redirect parts need are added now, to the table made
-- here and to one the plugin made, so none of those parts changes the schema:
--
-- - `match_kind`: 0 an exact source (every redirect so far), 1 a prefix, 2 a
--   pattern. The request lookup reads kind 0 alone; 1 and 2 are written by a
--   later part.
-- - `weight`: the order among prefix and pattern redirects.
-- - `target_item_id`: the item a redirect sends to, at its current alias;
--   `destination` is empty then. The redirect goes with its item. Indexed in
--   the next migration, concurrently.
-- - `origin`: 0 made by a person or an import, 1 made by an alias change
--   (written by a later part).
--
-- `tenant_id` is added too, for a table the plugin made before its 004.
--
-- Sources lose their trailing slash in a later file of their own
-- (`redirect_source_trailing_slash`), which takes only the rows' locks.
CREATE TABLE IF NOT EXISTS redirect (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    source VARCHAR(2048) NOT NULL,
    destination VARCHAR(2048) NOT NULL,
    status_code SMALLINT NOT NULL DEFAULT 301,
    language VARCHAR(12) NOT NULL DEFAULT 'en',
    created BIGINT NOT NULL DEFAULT EXTRACT(EPOCH FROM NOW())::bigint,
    tenant_id UUID NOT NULL DEFAULT '0193a5a0-0001-7000-8000-000000000001',
    CONSTRAINT uq_redirect_tenant_source_language UNIQUE (tenant_id, source, language)
);

-- The request lookup of a site is a probe of the unique key. The plugin's 001
-- adds `idx_redirect_source` and `idx_redirect_language` when it runs, as it
-- always did; the lookup of an install that is not a host, which names no
-- site, reads the first.
ALTER TABLE redirect
    ADD COLUMN IF NOT EXISTS tenant_id UUID NOT NULL
        DEFAULT '0193a5a0-0001-7000-8000-000000000001',
    ADD COLUMN IF NOT EXISTS match_kind SMALLINT NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS weight INTEGER NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS target_item_id UUID REFERENCES item(id) ON DELETE CASCADE,
    ADD COLUMN IF NOT EXISTS origin SMALLINT NOT NULL DEFAULT 0;

