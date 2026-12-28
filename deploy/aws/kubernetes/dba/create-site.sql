-- One site's database and roles (README, Adding a site). Run by the
-- add-site Job as the RDS master user, with psql variables db, owner and
-- app, and the passwords in the environment (OWNER_PASSWORD, APP_PASSWORD),
-- read with \getenv so they are never on a command line. Safe to run
-- again: it creates what is missing and sets the passwords and memberships
-- to what they should be. An empty or missing password stops it first.
--
-- The owner role owns the database, its schema and everything in it. The
-- servers log in as an app role (`<site>_app_a`; rotation alternates with
-- `_b`, decision 6) that is a member of the owner and acts as it from the
-- first statement (`SET ROLE` at login). It has to: Trovato runs DDL while it
-- serves, not only in the migrate Job (field indexes and their functions,
-- `gather/field_index.rs`; a plugin's tables when it is enabled). And every
-- object, whoever made it, is owned by the owner, so switching the servers
-- from `_a` to `_b` changes no ownership. The two logins exist for rotation,
-- not to fence the servers off from the schema.
\set ON_ERROR_STOP on
\getenv owner_password OWNER_PASSWORD
\getenv app_password APP_PASSWORD
\if :{?owner_password}
\else
  \set owner_password ''
\endif
\if :{?app_password}
\else
  \set app_password ''
\endif
SELECT :'owner_password' <> '' AND :'app_password' <> '' AS passwords_set \gset
\if :passwords_set
\else
  DO $$ BEGIN RAISE EXCEPTION 'OWNER_PASSWORD and APP_PASSWORD must be set'; END $$;
\endif

SELECT format('CREATE ROLE %I LOGIN', :'owner')
WHERE NOT EXISTS (SELECT FROM pg_roles WHERE rolname = :'owner') \gexec
SELECT format('CREATE ROLE %I LOGIN', :'app')
WHERE NOT EXISTS (SELECT FROM pg_roles WHERE rolname = :'app') \gexec

ALTER ROLE :"owner" WITH LOGIN NOCREATEDB NOCREATEROLE PASSWORD :'owner_password';
ALTER ROLE :"app" WITH LOGIN NOCREATEDB NOCREATEROLE PASSWORD :'app_password';

-- PostgreSQL 16: the master user may only create a database owned by a
-- role it can SET ROLE to.
GRANT :"owner" TO CURRENT_USER WITH SET TRUE;

-- The app acts as the owner: what it creates is the owner's.
GRANT :"owner" TO :"app" WITH INHERIT TRUE, SET TRUE;
ALTER ROLE :"app" SET role = :'owner';
-- Statement timeouts are Trovato's own; a runaway transaction is not.
ALTER ROLE :"app" SET idle_in_transaction_session_timeout = '60s';
-- The temporary files of one session: a plugin's query that sorts or joins more
-- than this fails instead of filling the disk. PostgreSQL lets only a superuser,
-- or a role granted SET on the parameter, set it. The RDS master user is neither,
-- so there it comes from the parameter group (modules/database), and this says so
-- and goes on.
SET trovato.app = :'app';
DO $$
BEGIN
  EXECUTE format('ALTER ROLE %I SET temp_file_limit = %L', current_setting('trovato.app'), '4GB');
EXCEPTION WHEN insufficient_privilege THEN
  RAISE NOTICE 'temp_file_limit was not set on the app role: only a superuser may. Set it for the whole server, on RDS in the parameter group.';
END $$;
RESET trovato.app;

SELECT format('CREATE DATABASE %I OWNER %I', :'db', :'owner')
WHERE NOT EXISTS (SELECT FROM pg_database WHERE datname = :'db') \gexec

-- A database that is there already must be this site's: never change one
-- that is not (postgres, template1, rdsadmin, another site's).
SELECT pg_get_userbyid(datdba) = :'owner' AS owns FROM pg_database WHERE datname = :'db' \gset
\if :owns
\else
  DO $$ BEGIN RAISE EXCEPTION 'that database exists and is not this site''s'; END $$;
\endif

-- No other site's roles may connect.
REVOKE ALL ON DATABASE :"db" FROM PUBLIC;

\connect :"db"
SET ROLE :"owner";
ALTER SCHEMA public OWNER TO :"owner";
REVOKE ALL ON SCHEMA public FROM PUBLIC;
RESET ROLE;
