-- One site's database and roles (README, Adding a site). Run by the
-- add-site Job as the RDS master user, with psql variables db, owner,
-- owner_password, app, app_password. Safe to run again: it creates what is
-- missing and sets the passwords and grants to what they should be.
--
-- The owner role owns the database and its schema and is the only role the
-- migrate Job uses: it is the one that can create tables and extensions.
-- The servers connect as the app role, which owns nothing and can only read
-- and write rows (decision 3), so a compromised server cannot drop a table
-- or change the schema.
\set ON_ERROR_STOP on

SELECT format('CREATE ROLE %I LOGIN', :'owner')
WHERE NOT EXISTS (SELECT FROM pg_roles WHERE rolname = :'owner') \gexec
SELECT format('CREATE ROLE %I LOGIN', :'app')
WHERE NOT EXISTS (SELECT FROM pg_roles WHERE rolname = :'app') \gexec

ALTER ROLE :"owner" WITH LOGIN NOCREATEDB NOCREATEROLE PASSWORD :'owner_password';
ALTER ROLE :"app" WITH LOGIN NOCREATEDB NOCREATEROLE PASSWORD :'app_password';
-- Statement timeouts are Trovato's own; a runaway connection is not.
ALTER ROLE :"app" SET idle_in_transaction_session_timeout = '60s';

-- PostgreSQL 16: the master user may only create a database owned by a
-- role it can SET ROLE to.
GRANT :"owner" TO CURRENT_USER WITH SET TRUE;

SELECT format('CREATE DATABASE %I OWNER %I', :'db', :'owner')
WHERE NOT EXISTS (SELECT FROM pg_database WHERE datname = :'db') \gexec

REVOKE ALL ON DATABASE :"db" FROM PUBLIC;
GRANT CONNECT, TEMPORARY ON DATABASE :"db" TO :"app";

\connect :"db"
SET ROLE :"owner";
ALTER SCHEMA public OWNER TO :"owner";
REVOKE ALL ON SCHEMA public FROM PUBLIC;
GRANT USAGE ON SCHEMA public TO :"app";

-- Every table, sequence and function the owner makes from now on (the
-- migrate Job, a plugin's migrations) is readable and writable by the app.
ALTER DEFAULT PRIVILEGES FOR ROLE :"owner" IN SCHEMA public
    GRANT SELECT, INSERT, UPDATE, DELETE, TRUNCATE, REFERENCES, TRIGGER ON TABLES TO :"app";
ALTER DEFAULT PRIVILEGES FOR ROLE :"owner" IN SCHEMA public
    GRANT USAGE, SELECT, UPDATE ON SEQUENCES TO :"app";
ALTER DEFAULT PRIVILEGES FOR ROLE :"owner" IN SCHEMA public
    GRANT EXECUTE ON FUNCTIONS TO :"app";
-- And what is already there, for a site whose tables exist (a rerun, a
-- restore).
GRANT SELECT, INSERT, UPDATE, DELETE, TRUNCATE, REFERENCES, TRIGGER ON ALL TABLES IN SCHEMA public TO :"app";
GRANT USAGE, SELECT, UPDATE ON ALL SEQUENCES IN SCHEMA public TO :"app";
GRANT EXECUTE ON ALL FUNCTIONS IN SCHEMA public TO :"app";
RESET ROLE;
