-- A second factor is required by default (B676) of every role with the every
-- permission setting, the network's administrator role among them, and of
-- every site's owner role. Every other role stays as it is: `authenticated`,
-- which everybody signed in holds, and the roles a site added.
--
-- `second_factor_by_default` says that a role's requirement came by default:
-- from this migration, or from the role being made with it. Ticking it on a
-- role that did not have it clears the flag. On a server where nobody could
-- set a factor up (no ENCRYPTION_KEY, and passkeys do not work at its address)
-- a requirement by default holds nobody at sign in, so that nobody is locked
-- out; one ticked by hand holds as before.
--
-- Expand step: the new column has a default and the previous release neither
-- reads nor writes it. The update only turns on a setting the previous release
-- already reads; a role that requires a factor already keeps it as it is.
-- The previous release knows nothing of the exemption above: on a server
-- where nobody could set a factor up it holds these roles' holders at the
-- setup pages. So `ENCRYPTION_KEY` is set on every server before the upgrade
-- (the upgrade note says so), and with it both releases work, also an
-- instance still on the previous one or a rollback to it.
ALTER TABLE roles
    ADD COLUMN IF NOT EXISTS second_factor_by_default BOOLEAN NOT NULL DEFAULT FALSE;

UPDATE roles
   SET requires_second_factor = TRUE,
       second_factor_by_default = TRUE
 WHERE NOT requires_second_factor
   AND (is_admin OR (tenant_id IS NOT NULL AND machine_name = 'owner'));
