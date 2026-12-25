-- What this plugin's first migrations made and media as items replaced (BG15
-- part 5). Forward-only.
--
-- 001 and 002 seed a public grid, the `media_browser` gather at `/media`, and
-- 003 gives the `media_admin` role the per type permissions of the `media`
-- content type. The kernel's `files_into_media` migrations took all three
-- off the sites that had them. They stay in this list because an installed
-- site records them, so an install that runs them now undoes them here, in the
-- same transaction: no grid, and the role holds the media permissions.
--
-- A site whose own content type is named `media` keeps the permissions of that
-- type, which bear the old names.

DELETE FROM gather_query WHERE query_id = 'media_browser';
DELETE FROM url_alias WHERE alias = '/media' AND source = '/gather/media_browser';

INSERT INTO role_permissions (role_id, permission)
SELECT p.role_id, renamed.new
FROM role_permissions p
JOIN roles r ON r.id = p.role_id
JOIN (VALUES
    ('create media content', 'create media'),
    ('edit media content', 'edit any media'),
    ('delete media content', 'delete any media')
) AS renamed(old, new) ON renamed.old = p.permission
WHERE NOT EXISTS (SELECT 1 FROM item_type t WHERE t.type = 'media' AND t.kind = 'content')
  AND NOT EXISTS (SELECT 1 FROM site_item_type s WHERE s.type = 'media' AND s.tenant_id = r.tenant_id)
ON CONFLICT DO NOTHING;

DELETE FROM role_permissions p USING roles r
WHERE r.id = p.role_id
  AND p.permission IN ('view media content', 'create media content',
                       'edit media content', 'delete media content')
  AND NOT EXISTS (SELECT 1 FROM item_type t WHERE t.type = 'media' AND t.kind = 'content')
  AND NOT EXISTS (SELECT 1 FROM site_item_type s WHERE s.type = 'media' AND s.tenant_id = r.tenant_id);
