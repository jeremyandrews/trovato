-- B429: `publish stages` (review a stage, publish it, discard entries from
-- it), granted to every role that already holds `administer site`, so the
-- roles that run a site today keep publishing stages. Superusers
-- (`users.is_admin`) hold every permission already. Forward only;
-- `ON CONFLICT DO NOTHING` so it is safe to re-run.
INSERT INTO role_permissions (role_id, permission)
SELECT DISTINCT role_id, 'publish stages'
FROM role_permissions
WHERE permission = 'administer site'
ON CONFLICT DO NOTHING;
