-- no-transaction
-- A file's public path, NFC normalized, within its site (BG83a): the second
-- half of the lookup `20270103013927_file_managed_uri_nfc_index.sql` serves,
-- for a file served at an address other than its storage key (hosted tenancy
-- S16). It holds only rows where `public_path` is set.
--
-- Compatible: an index, which the previous release never reads and which
-- every write it makes keeps. CONCURRENTLY, alone in this no-transaction
-- file, so building it does not block writes to `file_managed`. If a build
-- stops half way, `DROP INDEX CONCURRENTLY idx_file_managed_public_path_nfc`,
-- then run the migrations again.
CREATE INDEX CONCURRENTLY idx_file_managed_public_path_nfc
    ON file_managed (tenant_id, normalize(public_path, NFC)) WHERE public_path IS NOT NULL;
