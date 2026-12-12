-- Each blog's own `anonymous user` and `authenticated user` roles (BG52b).
--
-- On a blog's own host the permissions a visitor holds for not being signed
-- in, and an account for being signed in, come from the blog's two roles of
-- these names (`services::blog_roles::ANONYMOUS` and `AUTHENTICATED`), no
-- longer from the network's. Every blog has both: `seed_blog_implicit_roles`
-- gives a blog each role holding what the network's role of that name grants
-- at that moment that a blog role may hold, so the blog behaves as before
-- until a grant is taken away. A network only permission
-- (`models::role::is_network_only`) is never copied: no blog role holds one,
-- and the network's roles keep granting it on every blog. The default tenant
-- is the network itself and gets none.
--
-- A trigger seeds every blog inserted from now on, whatever inserts it: this
-- release's `tenant_service::create_blog`, the previous release's (which runs
-- beside this one during a rolling upgrade and knows nothing of these roles),
-- or anything else. Every blog that exists now is seeded below.
--
-- A blog that already has a role of either name keeps it and what it holds;
-- the network's grants are added to it, never taken from it. A network role
-- holding the storage name a blog role needs stops the seeding with an error
-- rather than leaving the blog without the role.
--
-- Additive: three functions, a trigger, two blog roles per blog and their
-- grants, each written so running the file again changes nothing. The previous release reads a blog role only through an assignment
-- in `user_tenant_role`, and nothing assigns these two.

-- Whether a blog role may hold `permission`, as `models::role::is_network_only`
-- says for the lists `NETWORK_ONLY_PERMISSIONS` and
-- `BLOG_USABLE_FORMAT_PERMISSIONS` as they stand now (a test holds it to
-- them; a later change to those lists replaces this function in a migration
-- of its own).
CREATE OR REPLACE FUNCTION blog_implicit_role_may_hold(permission TEXT) RETURNS BOOLEAN
LANGUAGE sql IMMUTABLE AS $$
    SELECT permission <> ALL (ARRAY[
        'administer site',
        'administer site configuration',
        'access site reports',
        'bypass maintenance mode',
        'administer content',
        'administer content types',
        'administer group types',
        'administer gathers',
        'administer text formats',
        'administer themes',
        'administer templates',
        'administer plugins',
        'administer access rules',
        'administer users',
        'access user profiles',
        'administer languages',
        'administer locale',
        'administer image styles',
        'administer oauth clients',
        'administer external login',
        'administer webhooks',
        'administer captcha',
        'administer seo',
        'use stages',
        'publish stages',
        'apply proposals',
        'clear caches',
        'run cron',
        'view timers',
        'administer timers',
        'configure ai',
        'view ai usage',
        'view audit log',
        'view pii'
    ])
    AND (
        permission NOT LIKE 'use %'
        OR permission LIKE 'use editorial transition %'
        OR permission = ANY (ARRAY[
            'use filtered_html',
            'use ai chat',
            'use ai assistant',
            'use ai embeddings',
            'use ai image generation',
            'use block editor',
            'use page builder'
        ])
    )
$$;

-- Give the blog `blog` its two implicit roles, each holding the network's
-- grants of the same name that a blog role may hold, as well as what it
-- already holds. Nothing for the default tenant.
CREATE OR REPLACE FUNCTION seed_blog_implicit_roles(blog UUID) RETURNS VOID
LANGUAGE plpgsql AS $$
DECLARE
    implicit RECORD;
    blog_role UUID;
BEGIN
    IF blog = '0193a5a0-0001-7000-8000-000000000001' THEN
        RETURN;
    END IF;
    FOR implicit IN
        SELECT * FROM (VALUES
            ('anonymous user', '00000000-0000-0000-0000-000000000001'::uuid),
            ('authenticated user', '00000000-0000-0000-0000-000000000002'::uuid)
        ) AS v (local_name, network_role)
    LOOP
        INSERT INTO roles (id, name, tenant_id, local_name)
        VALUES (gen_random_uuid(), implicit.local_name || '@' || blog::text, blog,
                implicit.local_name)
        ON CONFLICT (name) DO NOTHING;
        SELECT id INTO blog_role FROM roles
        WHERE tenant_id = blog AND local_name = implicit.local_name;
        IF blog_role IS NULL THEN
            RAISE EXCEPTION 'the role name %@% is taken by a network role', implicit.local_name, blog
                USING ERRCODE = 'unique_violation';
        END IF;
        INSERT INTO role_permissions (role_id, permission)
        SELECT blog_role, rp.permission
        FROM role_permissions rp
        WHERE rp.role_id = implicit.network_role
          AND blog_implicit_role_may_hold(rp.permission)
        ON CONFLICT DO NOTHING;
    END LOOP;
END;
$$;

CREATE OR REPLACE FUNCTION tenant_seed_implicit_roles() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    PERFORM seed_blog_implicit_roles(NEW.id);
    RETURN NULL;
END;
$$;

CREATE OR REPLACE TRIGGER tenant_seed_implicit_roles
    AFTER INSERT ON tenant
    FOR EACH ROW EXECUTE FUNCTION tenant_seed_implicit_roles();

SELECT seed_blog_implicit_roles(id) FROM tenant;
