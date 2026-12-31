-- BG57s26: a site's owner reads the site's own audit trail and tool
-- invocations on the site's own host.
--
-- `trovato site create` seeds the permission from now on
-- (`services::site_roles::OWNER_PERMISSIONS`); this gives it to the `owner`
-- role of every site there already is, and to no other role. By its machine
-- name: the label is the site's to change.
INSERT INTO role_permissions (role_id, permission)
SELECT r.id, 'view site audit trail'
FROM roles r
WHERE r.tenant_id IS NOT NULL
  AND r.tenant_id <> '0193a5a0-0001-7000-8000-000000000001'
  AND r.machine_name = 'owner'
ON CONFLICT DO NOTHING;
