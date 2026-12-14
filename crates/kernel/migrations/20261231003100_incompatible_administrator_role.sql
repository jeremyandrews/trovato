-- Administrator becomes an ordinary role (BG94).
--
-- `users.is_admin` made one account special by a flag. The role now carries the
-- property, as Drupal's does: a user holding any role with `is_admin` true has
-- every permission, and nothing else grants all permissions.
--
--   1. `roles.is_admin` is added (default false).
--   2. The `administrator` role is created with it set, or an existing role of
--      that name is reused and has it set.
--   3. Every account that carried `users.is_admin` is assigned that role, so
--      its effective permissions are the same before and after. Only network
--      accounts (the default tenant) are assigned: a blog's account cannot
--      hold a network role (`user_roles_network_account`), and on a blog host
--      the flag never granted what a role now would.
--   4. `users.is_admin` is dropped.
--
-- Named `incompatible`: the previous release reads the dropped column on every
-- account load, so it cannot serve on this schema. A rollback across it fails
-- loudly at boot instead of running with every administrator demoted. The
-- upgrade needs the brief downtime `UPGRADING.md` describes.
--
-- Safe on a populated database and idempotent: the column is added with
-- IF NOT EXISTS, the role and the assignments are inserted with ON CONFLICT
-- DO NOTHING, and the backfill and the drop run only while the column exists.
-- The statements touch the `roles` table, one `user_roles` row per
-- administrator (a handful) and `users` once (a catalog change for the drop).
--
ALTER TABLE roles ADD COLUMN IF NOT EXISTS is_admin BOOLEAN NOT NULL DEFAULT false;

INSERT INTO roles (id, name, is_admin)
VALUES (gen_random_uuid(), 'administrator', true)
ON CONFLICT (name) DO UPDATE SET is_admin = true;

DO $$
DECLARE
    admin_role UUID;
    skipped BIGINT := 0;
BEGIN
    IF EXISTS (
        SELECT 1 FROM information_schema.columns
        WHERE table_schema = current_schema()
          AND table_name = 'users' AND column_name = 'is_admin'
    ) THEN
        SELECT id INTO admin_role FROM roles WHERE name = 'administrator';
        EXECUTE $q$
            INSERT INTO user_roles (user_id, role_id)
            SELECT u.id, $1 FROM users u
            WHERE u.is_admin AND u.tenant_id = '0193a5a0-0001-7000-8000-000000000001'
            ON CONFLICT DO NOTHING
        $q$ USING admin_role;
        EXECUTE $q$
            SELECT count(*) FROM users
            WHERE is_admin AND tenant_id <> '0193a5a0-0001-7000-8000-000000000001'
        $q$ INTO skipped;
        IF skipped > 0 THEN
            RAISE NOTICE '% blog account(s) carried users.is_admin and are not given the network administrator role', skipped;
        END IF;
        ALTER TABLE users DROP COLUMN is_admin;
    END IF;
END
$$;
