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
-- account does. A blog role is assigned on its own blog only, and never
-- network wide: the two triggers below refuse either, whatever writes the
-- row. The previous release reads `user_roles` alone, so it never sees an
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

-- A blog role is assigned on its own blog only.
CREATE FUNCTION user_tenant_role_own_blog() RETURNS trigger AS $$
BEGIN
    IF EXISTS (
        SELECT 1 FROM roles
        WHERE id = NEW.role_id AND tenant_id IS NOT NULL AND tenant_id <> NEW.tenant_id
    ) THEN
        RAISE EXCEPTION 'role % belongs to another blog', NEW.role_id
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
