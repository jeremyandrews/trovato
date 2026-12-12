-- Each blog's own `anonymous user` and `authenticated user` roles (BG52b).
--
-- On a blog's own host the permissions a visitor holds for being anonymous,
-- and an account for being signed in, come from the blog's two roles of
-- these names (`services::blog_roles::ANONYMOUS` and `AUTHENTICATED`), no
-- longer from the network's. Every blog created from this release on is
-- seeded with both (`blog_roles::seed_blog_in`); this seeds the blogs that
-- already exist the same way: each role holding what the network's role of
-- that name grants today that a blog role may hold, so every existing blog
-- behaves exactly as before until its owner or the operator removes a grant.
-- A network only permission (`models::role::is_network_only`) is never
-- copied: no blog role holds one, and the network's roles keep granting it
-- on every blog. The default tenant is the network itself and gets none.
--
-- A blog that already has a role of either name keeps it and what it holds;
-- the network's grants are added to it, never taken from it.
--
-- Additive: two blog roles per blog and their grants. The previous release
-- reads a blog role only through an assignment in `user_tenant_role`, and
-- nothing assigns these two, so it never sees them.

CREATE TEMPORARY TABLE blog_implicit_network_only (permission TEXT NOT NULL)
    ON COMMIT DROP;
-- `models::role::NETWORK_ONLY_PERMISSIONS`, which a unit test holds equal.
INSERT INTO blog_implicit_network_only (permission) VALUES
    ('administer site'),
    ('administer site configuration'),
    ('access site reports'),
    ('bypass maintenance mode'),
    ('administer content'),
    ('administer content types'),
    ('administer group types'),
    ('administer gathers'),
    ('administer text formats'),
    ('administer themes'),
    ('administer templates'),
    ('administer plugins'),
    ('administer access rules'),
    ('administer users'),
    ('access user profiles'),
    ('administer languages'),
    ('administer locale'),
    ('administer image styles'),
    ('administer oauth clients'),
    ('administer external login'),
    ('administer webhooks'),
    ('administer captcha'),
    ('administer seo'),
    ('use stages'),
    ('publish stages'),
    ('apply proposals'),
    ('clear caches'),
    ('run cron'),
    ('view timers'),
    ('administer timers'),
    ('configure ai'),
    ('view ai usage'),
    ('view audit log'),
    ('view pii');

CREATE TEMPORARY TABLE blog_implicit_usable_format (permission TEXT NOT NULL)
    ON COMMIT DROP;
-- `models::role::BLOG_USABLE_FORMAT_PERMISSIONS`, which a unit test holds
-- equal: the `use ...` permissions a blog role may hold.
INSERT INTO blog_implicit_usable_format (permission) VALUES
    ('use filtered_html'),
    ('use ai chat'),
    ('use ai assistant'),
    ('use ai embeddings'),
    ('use ai image generation'),
    ('use block editor'),
    ('use page builder');

INSERT INTO roles (id, name, tenant_id, local_name)
SELECT gen_random_uuid(), implicit.local_name || '@' || t.id::text, t.id, implicit.local_name
FROM tenant t
CROSS JOIN (VALUES ('anonymous user'), ('authenticated user')) AS implicit (local_name)
WHERE t.id <> '0193a5a0-0001-7000-8000-000000000001'
ON CONFLICT (name) DO NOTHING;

INSERT INTO role_permissions (role_id, permission)
SELECT r.id, rp.permission
FROM roles r
JOIN role_permissions rp
  ON rp.role_id = CASE r.local_name
                      WHEN 'anonymous user' THEN '00000000-0000-0000-0000-000000000001'::uuid
                      ELSE '00000000-0000-0000-0000-000000000002'::uuid
                  END
WHERE r.tenant_id IS NOT NULL
  AND r.tenant_id <> '0193a5a0-0001-7000-8000-000000000001'
  AND r.local_name IN ('anonymous user', 'authenticated user')
  AND rp.permission NOT IN (SELECT permission FROM blog_implicit_network_only)
  AND (rp.permission NOT LIKE 'use %'
       OR rp.permission LIKE 'use editorial transition %'
       OR rp.permission IN (SELECT permission FROM blog_implicit_usable_format))
ON CONFLICT DO NOTHING;
