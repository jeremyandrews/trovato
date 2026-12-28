-- What the role the kernel connects as may use on the server. Run once by a
-- superuser: by the postgres image when Compose makes a new volume, and by
-- scripts/ci-database-role.sh in CI. On AWS create-site.sql does the same.
--
-- The temporary files of one session: a plugin's query that sorts or joins more
-- than this fails instead of filling the disk. PostgreSQL lets only a superuser
-- set it, so the kernel cannot set it for itself. The building of a large index
-- uses temporary files too, so leave room for one.
ALTER ROLE CURRENT_USER SET temp_file_limit = '4GB';
