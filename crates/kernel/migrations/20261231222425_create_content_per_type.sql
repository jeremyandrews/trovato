-- B656: creating content is decided per content type.
--
-- `create content` let a role create an item of any content type through the
-- tools, whatever it was granted for each type. `create {type} content` alone
-- decides now, on every path. So that nobody loses access, each role holding
-- `create content` is given `create {type} content` for every content type it
-- could create that way, and then loses `create content`:
--
-- - a role of the network or of a single site: the network's content types;
-- - a role of a site: those and the site's own.
--
-- Content types only. A media item and a comment are created by permissions of
-- their own, which `create content` never stood in for. An anonymous visitor
-- could create nothing through the tools, which refuse one who is not signed
-- in, so the `anonymous` roles are given nothing: a grant here would open the
-- item forms to every visitor.
--
-- The previous release decides a type by its own permission on every path too,
-- so it lets the same people create the same types. The group permission named
-- `create content` is stored with group roles and is not touched.
INSERT INTO role_permissions (role_id, permission)
SELECT held.role_id, 'create ' || offered.type || ' content'
FROM role_permissions held
JOIN roles r ON r.id = held.role_id
JOIN (
    SELECT type, NULL::uuid AS site FROM item_type WHERE kind = 'content'
    UNION ALL
    SELECT type, tenant_id FROM site_item_type
) offered ON offered.site IS NULL OR offered.site = r.tenant_id
WHERE held.permission = 'create content'
  AND r.machine_name <> 'anonymous'
ON CONFLICT DO NOTHING;

DELETE FROM role_permissions WHERE permission = 'create content';
