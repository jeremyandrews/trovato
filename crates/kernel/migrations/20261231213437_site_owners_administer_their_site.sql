-- B656: the owner of a hosted site administers that site.
--
-- `trovato site create` gives the `owner` role the every permission setting
-- from now on (`services::site_roles`); this gives it to the `owner` role of
-- every site there already is, and to no other role. The role is found by its
-- machine name: its label is the site's to change. The default tenant is the
-- network, which has no owner role of this kind.
--
-- The setting of a site's own role holds on that site alone and never gives a
-- permission of the network's (`models::role::administrator_holds`). The
-- previous release reads it the same way, and the permissions the role lists
-- stay as they are.
UPDATE roles
SET is_admin = TRUE
WHERE tenant_id IS NOT NULL
  AND tenant_id <> '0193a5a0-0001-7000-8000-000000000001'
  AND machine_name = 'owner'
  AND NOT is_admin;
