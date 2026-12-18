-- A site's owner administers the site's own group types (BG65): every
-- existing site's `owner` role is given `administer site group types`, as a
-- new site's owner is seeded with it. The network's own site is skipped: its
-- roles are the network's. `administer group types` stays network only.
INSERT INTO role_permissions (role_id, permission)
SELECT r.id, 'administer site group types'
FROM roles r
WHERE r.tenant_id IS NOT NULL
  AND r.tenant_id <> '0193a5a0-0001-7000-8000-000000000001'
  AND r.local_name = 'owner'
ON CONFLICT DO NOTHING;
