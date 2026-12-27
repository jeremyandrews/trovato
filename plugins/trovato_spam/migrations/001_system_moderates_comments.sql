-- The queue worker writes its verdict as the site's `system` account, through
-- the item service. Reading a comment that waits for review, and changing its
-- status, is what `administer comments` allows.
-- Forward-only migration; no rollback.

INSERT INTO role_permissions (role_id, permission)
SELECT r.id, 'administer comments'
FROM roles r
WHERE r.machine_name = 'system'
  AND (r.tenant_id IS NULL OR site_implicit_role_may_hold('administer comments'))
ON CONFLICT (role_id, permission) DO NOTHING;
