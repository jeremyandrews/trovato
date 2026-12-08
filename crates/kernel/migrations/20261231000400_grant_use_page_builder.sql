-- Preserve layout editing for existing site role permissions.
-- This is a one time correction, not a rule. Future grants are independent.
INSERT INTO role_permissions (role_id, permission)
SELECT DISTINCT role_id, 'use page builder'
FROM role_permissions
WHERE permission IN ('create content', 'edit own content', 'edit any content')
   OR permission LIKE 'create % content'
   OR permission LIKE 'edit % content'
   OR EXISTS (
       SELECT 1 FROM item_type
       WHERE permission IN ('edit own ' || type, 'edit any ' || type)
   )
ON CONFLICT DO NOTHING;
