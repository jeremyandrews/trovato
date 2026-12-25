-- no-transaction
-- trovato:contract 0.107.0: 0.107.0 never writes `public_path`, which 20261231044204 adds, and the index holds only rows where it is set, so no write of the previous release can break the rule
-- One file per address within a site (hosted tenancy part S16): a request for
-- `/files/kt/logo.png` on a blog's host finds at most one of the blog's files
-- by `public_path`, and the lookup is this index.
--
-- CONCURRENTLY, alone in this no-transaction file, so building it does not
-- block writes to `file_managed`. It sorts after
-- `20261231044204_file_managed_public_path.sql`, which adds the column; every
-- row is `NULL` then, so the build finds no duplicate.
CREATE UNIQUE INDEX CONCURRENTLY idx_file_managed_public_path
    ON file_managed (tenant_id, public_path) WHERE public_path IS NOT NULL;
