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
--      accounts (the default tenant) are assigned: a site's account cannot
--      hold a network role (`user_roles_network_account`), and on a site host
--      the flag never granted what a role now would.
--   4. `users.is_admin` is dropped, and `seed_principals`, which wrote it,
--      is replaced by the same function without it.
--
-- Named `incompatible`: the previous release reads the dropped column on every
-- account load, so it cannot serve on this schema. A rollback across it fails
-- loudly at boot instead of running with every administrator demoted. The
-- upgrade needs the brief downtime `UPGRADING.md` describes.
--
-- Safe on a populated database and idempotent: the column is added with
-- IF NOT EXISTS, the assignments are inserted with ON CONFLICT
-- DO NOTHING, and everything else runs only while `users.is_admin` exists, so a
-- replay changes nothing (it never undoes an operator's later edit).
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
    new_name TEXT;
    skipped BIGINT := 0;
BEGIN
    -- The role is found by its machine name (`20261231003401`), never by its
    -- label.
    SELECT id INTO existing FROM roles
    WHERE machine_name = 'administrator' AND tenant_id IS NULL;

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
            -- A name no role has, so no existing member is promoted.
            new_name := CASE WHEN existing IS NULL THEN 'administrator' ELSE 'site administrator' END;
            WHILE EXISTS (SELECT 1 FROM roles WHERE name = new_name) LOOP
                new_name := new_name || ' ' || (floor(random() * 90000) + 10000)::int;
            END LOOP;
            -- The machine name is derived from the label by
            -- `roles_default_machine_name`, unique among network roles.
            INSERT INTO roles (id, name, is_admin)
            VALUES (gen_random_uuid(), new_name, true)
            RETURNING id INTO admin_role;
            IF existing IS NOT NULL THEN
                RAISE NOTICE 'a role named administrator already has members who are not administrators; the administrators hold the new role "%" instead', new_name;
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
            RAISE NOTICE '% site account(s) carried users.is_admin and are not given a network role', skipped;
        END IF;
        ALTER TABLE users DROP COLUMN is_admin;
    END IF;
END
$$;

-- `seed_principals` (as `20261231003401` left it) wrote the dropped column;
-- the same function without it, so a new tenant still gets its service
-- accounts.
CREATE OR REPLACE FUNCTION seed_principals(tenant UUID) RETURNS VOID
LANGUAGE plpgsql AS $$
DECLARE
    net CONSTANT UUID := '0193a5a0-0001-7000-8000-000000000001';
    sys_id UUID;
    site_role UUID;
    kind TEXT;
    wanted TEXT;
    taken TEXT;
    n INT;
BEGIN
    FOREACH kind IN ARRAY ARRAY['system', 'deleted'] LOOP
        IF NOT EXISTS (SELECT 1 FROM users WHERE tenant_id = tenant AND service_kind = kind) THEN
            wanted := CASE kind WHEN 'system' THEN 'system' ELSE 'deleted user' END;
            -- A name a person already has stays theirs: the first free one of
            -- `wanted (service)`, `wanted (service 2)`, and so on.
            taken := wanted;
            n := 1;
            WHILE EXISTS (SELECT 1 FROM users WHERE tenant_id = tenant AND LOWER(name) = LOWER(taken)) LOOP
                taken := wanted || ' (service' || CASE WHEN n = 1 THEN '' ELSE ' ' || n::text END || ')';
                n := n + 1;
            END LOOP;
            INSERT INTO users (id, name, pass, mail, status, tenant_id, service_kind)
            VALUES (gen_random_uuid(), taken, '', '', 0, tenant, kind);
        END IF;
    END LOOP;

    SELECT id INTO sys_id FROM users WHERE tenant_id = tenant AND service_kind = 'system';
    IF tenant = net THEN
        INSERT INTO user_roles (user_id, role_id)
        SELECT sys_id, r.id FROM roles r WHERE r.machine_name = 'system' AND r.tenant_id IS NULL
        ON CONFLICT DO NOTHING;
    ELSE
        INSERT INTO roles (id, name, tenant_id, local_name, machine_name)
        VALUES (gen_random_uuid(), 'system@' || tenant::text, tenant, 'system', 'system')
        ON CONFLICT DO NOTHING;
        SELECT id INTO site_role FROM roles WHERE tenant_id = tenant AND machine_name = 'system';
        INSERT INTO role_permissions (role_id, permission)
        SELECT site_role, rp.permission
        FROM role_permissions rp JOIN roles n ON n.id = rp.role_id
        WHERE n.machine_name = 'system' AND n.tenant_id IS NULL
          AND site_implicit_role_may_hold(rp.permission)
        ON CONFLICT DO NOTHING;
    END IF;
END;
$$;
