-- Administrator becomes an ordinary role (BG94).
--
-- `users.is_admin` made one account special by a flag. The role now carries the
-- property, as Drupal's does: a user holding any role with `is_admin` true has
-- every permission, and nothing else grants all permissions.
--
--   1. `roles.is_admin` is added (default false).
--   2. The `administrator` role is created with it set. A role already named
--      that is reused and given it, unless it has members who were not
--      administrators (they would be promoted): then the administrators get a
--      new role, `site administrator`, and the old one is left as it was.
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

DO $$
DECLARE
    network CONSTANT UUID := '0193a5a0-0001-7000-8000-000000000001';
    existing UUID;
    admin_role UUID;
    would_promote BOOLEAN := false;
    skipped BIGINT := 0;
BEGIN
    SELECT id INTO existing FROM roles WHERE name = 'administrator';

    IF EXISTS (
        SELECT 1 FROM information_schema.columns
        WHERE table_schema = current_schema()
          AND table_name = 'users' AND column_name = 'is_admin'
    ) THEN
        -- Reusing a role already named `administrator` would promote any
        -- member of it who was not an administrator. Nobody gains anything
        -- in this migration, so then the role is left as it is and the
        -- administrators get a new one.
        IF existing IS NOT NULL THEN
            EXECUTE $q$
                SELECT EXISTS (
                    SELECT 1 FROM user_roles ur JOIN users u ON u.id = ur.user_id
                    WHERE ur.role_id = $1 AND NOT u.is_admin)
            $q$ INTO would_promote USING existing;
        END IF;
        IF existing IS NOT NULL AND NOT would_promote THEN
            UPDATE roles SET is_admin = true WHERE id = existing;
            admin_role := existing;
        ELSE
            INSERT INTO roles (id, name, is_admin)
            VALUES (gen_random_uuid(),
                    CASE WHEN existing IS NULL THEN 'administrator' ELSE 'site administrator' END,
                    true)
            ON CONFLICT (name) DO UPDATE SET is_admin = true
            RETURNING id INTO admin_role;
            IF existing IS NOT NULL THEN
                RAISE NOTICE 'a role named administrator already has members who are not administrators; the administrators hold the new role "site administrator" instead';
            END IF;
        END IF;

        EXECUTE $q$
            INSERT INTO user_roles (user_id, role_id)
            SELECT u.id, $1 FROM users u
            WHERE u.is_admin AND u.tenant_id = $2
            ON CONFLICT DO NOTHING
        $q$ USING admin_role, network;
        EXECUTE $q$
            SELECT count(*) FROM users WHERE is_admin AND tenant_id <> $1
        $q$ INTO skipped USING network;
        IF skipped > 0 THEN
            RAISE NOTICE '% blog account(s) carried users.is_admin and are not given a network role', skipped;
        END IF;
        ALTER TABLE users DROP COLUMN is_admin;
    ELSIF existing IS NULL THEN
        INSERT INTO roles (id, name, is_admin)
        VALUES (gen_random_uuid(), 'administrator', true)
        ON CONFLICT (name) DO NOTHING;
    ELSE
        UPDATE roles SET is_admin = true WHERE id = existing AND NOT is_admin;
    END IF;
END
$$;
