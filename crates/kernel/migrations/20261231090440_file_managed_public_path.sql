-- The address a file is served at when it differs from its storage key
-- (hosted tenancy part S16, `docs/design/hosted-tenancy.md`, "Files per
-- site").
--
-- On a `host` mode install every object a site's files occupy is under the
-- site's prefix (`local://{site}/...`), so moving a site copies one prefix.
-- An imported file keeps the address its content names: its object is at
-- `{site}/kt/logo.png` and it is served at `/files/kt/logo.png`, which is its
-- `public_path`. Serving looks a request up by public path within the request's site
-- first, then by storage key, so two sites may each serve one address from
-- bytes under their own prefixes.
--
-- Compatible: a nullable column with no default, which the previous release
-- never reads or writes; `NULL` is a file served at its storage key, as every
-- file is today. The unique index is
-- 20261231093403_file_managed_public_path_index.sql, built concurrently.
-- Reversed by `DROP INDEX idx_file_managed_public_path; ALTER TABLE
-- file_managed DROP COLUMN public_path;`.

ALTER TABLE file_managed ADD COLUMN public_path TEXT;
