-- no-transaction
-- A file's storage key, NFC normalized, within its site (BG83a): a text or a
-- request that types an accent one way (`caffè.jpg`, composed) names a file
-- stored the other way (`caffè.jpg`, decomposed, as files from a Mac often
-- are) when no file matches exactly and exactly one matches once both are
-- normalized (`crate::file::address::resolved_sql`). The lookup is this index.
--
-- Compatible: an index, which the previous release never reads and which
-- every write it makes keeps. CONCURRENTLY, alone in this no-transaction
-- file, so building it does not block writes to `file_managed`. If a build
-- stops half way, `DROP INDEX CONCURRENTLY idx_file_managed_uri_nfc`, then
-- run the migrations again.
CREATE INDEX CONCURRENTLY idx_file_managed_uri_nfc
    ON file_managed (tenant_id, normalize(uri, NFC));
