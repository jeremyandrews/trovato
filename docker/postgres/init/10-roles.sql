-- The roles of a development or test server, as create-site.sql makes them on
-- AWS (deploy/aws/kubernetes/dba): an owner role that owns the databases and
-- everything in them, and an app role the kernel and the tests connect as,
-- which acts as the owner from its first statement. Neither is a superuser, so
-- what needs one fails here and not first in production. Unlike there, both may
-- create databases, because tests make their own.
--
-- Run by a superuser in the app's database, with APP_ROLE and APP_PASSWORD in
-- the environment: by the postgres image when Compose makes a new volume, by
-- scripts/ci-database-role.sh in CI, and by docker/postgres/move-to-plain-role.sh
-- on an old volume. Safe to run again.
\set ON_ERROR_STOP on
\getenv app APP_ROLE
\getenv app_password APP_PASSWORD
\if :{?app}
\else
  \set app ''
\endif
\if :{?app_password}
\else
  \set app_password ''
\endif
SELECT :'app' <> '' AND :'app_password' <> '' AS given \gset
\if :given
\else
  DO $$ BEGIN RAISE EXCEPTION 'APP_ROLE and APP_PASSWORD must be set'; END $$;
\endif
SELECT :'app' || '_owner' AS owner \gset

-- A superuser that gets the app's name stays one, and nobody would notice.
SELECT EXISTS (SELECT FROM pg_roles WHERE rolsuper AND rolname IN (:'app', :'owner')) AS taken \gset
\if :taken
  DO $$ BEGIN RAISE EXCEPTION 'the app role or its owner role is a superuser: see "The development database role is not a superuser" in UPGRADING.md'; END $$;
\endif

SELECT format('CREATE ROLE %I', :'owner')
WHERE NOT EXISTS (SELECT FROM pg_roles WHERE rolname = :'owner') \gexec
SELECT format('CREATE ROLE %I', :'app')
WHERE NOT EXISTS (SELECT FROM pg_roles WHERE rolname = :'app') \gexec
ALTER ROLE :"owner" WITH NOLOGIN INHERIT CREATEDB NOCREATEROLE NOREPLICATION NOBYPASSRLS;
ALTER ROLE :"app" WITH LOGIN INHERIT CREATEDB NOCREATEROLE NOREPLICATION NOBYPASSRLS PASSWORD :'app_password';
SELECT current_setting('server_version_num')::int >= 160000 AS grant_options \gset
\if :grant_options
  GRANT :"owner" TO :"app" WITH INHERIT TRUE, SET TRUE;
\else
  -- Before PostgreSQL 16 a member always may do both.
  GRANT :"owner" TO :"app";
\endif
ALTER ROLE :"app" SET role = :'owner';

-- The temporary files of one session: a plugin's query that sorts or joins more
-- than this fails instead of filling the disk. PostgreSQL lets only a superuser
-- set it, so the kernel cannot set it for itself. The building of a large index
-- uses temporary files too, so leave room for one.
ALTER ROLE :"app" SET temp_file_limit = '4GB';

SELECT format('ALTER DATABASE %I OWNER TO %I', current_database(), :'owner') \gexec

-- Only a superuser may create pgvector. In template1 too, so that a database the
-- app creates later has it. An image without pgvector goes on without.
SELECT 'CREATE EXTENSION IF NOT EXISTS vector'
FROM pg_available_extensions WHERE name = 'vector' \gexec
SELECT current_database() AS app_database \gset
\connect template1
SELECT 'CREATE EXTENSION IF NOT EXISTS vector'
FROM pg_available_extensions WHERE name = 'vector' \gexec
\connect :"app_database"
