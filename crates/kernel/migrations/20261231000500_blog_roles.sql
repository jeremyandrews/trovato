-- Hosted tenancy part 8: blog roles are ordinary roles scoped to one blog.
--
-- A role is the network's (`tenant_id` NULL, every row stored before this) or
-- one blog's own. A blog role's name on its blog is `local_name`; its `name`
-- is a storage key (`<local_name>@<tenant id>`) so the existing unique key on
-- `roles (name)` keeps holding, which every `ON CONFLICT (name)` in a plugin
-- migration names as its arbiter, and makes each blog's names unique among
-- its own. Deleting a blog deletes its roles.
--
-- `user_roles` stays what it was: network wide assignments, read by every
-- path outside a blog exactly as before. An assignment on one blog is a row
-- of `user_tenant_role`, which needs the user to be a member of the blog
-- (`user_tenant`) and goes when the membership, the blog, the role or the
-- account does. Only a blog's own roles are assigned on it, and a blog role
-- is never assigned network wide: the two triggers below refuse either,
-- whatever writes the row. The previous release reads `user_roles` alone, so it never sees an
-- assignment on a blog and never grants a blog role anything.
ALTER TABLE roles
    ADD COLUMN IF NOT EXISTS tenant_id UUID NULL
    REFERENCES tenant(id) ON DELETE CASCADE;
ALTER TABLE roles ADD COLUMN IF NOT EXISTS local_name VARCHAR(255) NULL;

CREATE TABLE user_tenant_role (
    user_id UUID NOT NULL,
    tenant_id UUID NOT NULL,
    role_id UUID NOT NULL REFERENCES roles(id) ON DELETE CASCADE,
    created BIGINT NOT NULL DEFAULT EXTRACT(EPOCH FROM NOW())::BIGINT,
    PRIMARY KEY (user_id, tenant_id, role_id),
    FOREIGN KEY (user_id, tenant_id) REFERENCES user_tenant(user_id, tenant_id) ON DELETE CASCADE
);
CREATE INDEX idx_user_tenant_role_tenant ON user_tenant_role (tenant_id, role_id);

-- Only the blog's own roles are assigned on a blog: neither another blog's
-- role nor a network role.
CREATE FUNCTION user_tenant_role_own_blog() RETURNS trigger AS $$
BEGIN
    IF NOT EXISTS (
        SELECT 1 FROM roles WHERE id = NEW.role_id AND tenant_id = NEW.tenant_id
    ) THEN
        RAISE EXCEPTION 'role % is not a role of this blog', NEW.role_id
            USING ERRCODE = 'check_violation';
    END IF;
    RETURN NEW;
END;
$$ LANGUAGE plpgsql;

CREATE TRIGGER user_tenant_role_own_blog
    BEFORE INSERT OR UPDATE ON user_tenant_role
    FOR EACH ROW EXECUTE FUNCTION user_tenant_role_own_blog();

-- A blog role is never assigned network wide.
CREATE FUNCTION user_roles_no_blog_role() RETURNS trigger AS $$
BEGIN
    IF EXISTS (SELECT 1 FROM roles WHERE id = NEW.role_id AND tenant_id IS NOT NULL) THEN
        RAISE EXCEPTION 'role % is a blog role and is assigned on its blog only', NEW.role_id
            USING ERRCODE = 'check_violation';
    END IF;
    RETURN NEW;
END;
$$ LANGUAGE plpgsql;

CREATE TRIGGER user_roles_no_blog_role
    BEFORE INSERT OR UPDATE ON user_roles
    FOR EACH ROW EXECUTE FUNCTION user_roles_no_blog_role();

-- Blogs created before this release get the roles every new blog is created
-- with (`services::blog_roles::SEEDED_ROLES`, which a unit test holds equal
-- to this list), and the members they had, each one the blog's creator, hold
-- `owner` on it. Without this an existing blog's owner would hold nothing on
-- their own blog once this release reads blog assignments.
CREATE TEMPORARY TABLE blog_roles_seed (local_name TEXT NOT NULL, permission TEXT NOT NULL)
    ON COMMIT DROP;
INSERT INTO blog_roles_seed (local_name, permission) VALUES
    ('owner', 'access content'),
    ('owner', 'search content'),
    ('owner', 'create content'),
    ('owner', 'edit own content'),
    ('owner', 'edit any content'),
    ('owner', 'delete own content'),
    ('owner', 'delete any content'),
    ('owner', 'publish content'),
    ('owner', 'view own unpublished content'),
    ('owner', 'view revisions'),
    ('owner', 'delete revisions'),
    ('owner', 'view latest version'),
    ('owner', 'access content overview'),
    ('owner', 'use editorial transition create_new_draft'),
    ('owner', 'use editorial transition publish'),
    ('owner', 'use editorial transition archive'),
    ('owner', 'use editorial transition archived_draft'),
    ('owner', 'use editorial transition archived_published'),
    ('owner', 'access administration pages'),
    ('owner', 'administer categories'),
    ('owner', 'create category terms'),
    ('owner', 'edit category terms'),
    ('owner', 'delete category terms'),
    ('owner', 'access files'),
    ('owner', 'administer comments'),
    ('owner', 'post comments'),
    ('owner', 'edit own comments'),
    ('owner', 'delete own comments'),
    ('owner', 'skip comment approval'),
    ('owner', 'administer redirects'),
    ('owner', 'administer groups'),
    ('owner', 'bypass group access'),
    ('owner', 'view own blog mail'),
    ('owner', 'administer blog members'),
    ('owner', 'use filtered_html'),
    ('owner', 'use page builder'),
    ('author', 'access content'),
    ('author', 'search content'),
    ('author', 'create content'),
    ('author', 'edit own content'),
    ('author', 'delete own content'),
    ('author', 'publish content'),
    ('author', 'view own unpublished content'),
    ('author', 'access content overview'),
    ('author', 'access files'),
    ('author', 'post comments'),
    ('author', 'edit own comments'),
    ('author', 'delete own comments'),
    ('author', 'use filtered_html'),
    ('author', 'use page builder'),
    ('moderator', 'access content'),
    ('moderator', 'administer comments'),
    ('moderator', 'post comments'),
    ('moderator', 'skip comment approval');

INSERT INTO roles (id, name, tenant_id, local_name)
SELECT gen_random_uuid(), seeded.local_name || '@' || t.id::text, t.id, seeded.local_name
FROM tenant t
CROSS JOIN (SELECT DISTINCT local_name FROM blog_roles_seed) seeded
WHERE t.id <> '0193a5a0-0001-7000-8000-000000000001'
ON CONFLICT (name) DO NOTHING;

INSERT INTO role_permissions (role_id, permission)
SELECT r.id, seeded.permission
FROM blog_roles_seed seeded
JOIN roles r ON r.local_name = seeded.local_name AND r.tenant_id IS NOT NULL
ON CONFLICT DO NOTHING;

INSERT INTO user_tenant_role (user_id, tenant_id, role_id)
SELECT ut.user_id, ut.tenant_id, r.id
FROM user_tenant ut
JOIN roles r ON r.tenant_id = ut.tenant_id AND r.local_name = 'owner'
WHERE ut.is_active
ON CONFLICT DO NOTHING;
