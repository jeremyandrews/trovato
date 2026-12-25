-- BG146: a site's owner changes the site's own settings (name, slogan, email
-- address for replies, front page and llms.txt text) on the site's own host.
--
-- `trovato site create` seeds the permission from now on
-- (`services::site_roles::OWNER_PERMISSIONS`); this gives it to the `owner`
-- role of every site there already is, and to no other role.
INSERT INTO role_permissions (role_id, permission)
SELECT r.id, 'administer site settings'
FROM roles r
WHERE r.tenant_id IS NOT NULL
  AND r.tenant_id <> '0193a5a0-0001-7000-8000-000000000001'
  AND r.local_name = 'owner'
ON CONFLICT DO NOTHING;
