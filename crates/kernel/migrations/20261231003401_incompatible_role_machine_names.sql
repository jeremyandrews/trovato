-- BG96: a role has a machine name that never changes and a label people read.
--
-- Until now a role's `name` was both: the edit form renamed it, and the group
-- rules, upload limits, AI token budgets, rate limits, tile visibility and the
-- sites' implicit roles all found the role by that very string. Renaming
-- "authenticated user" silently stopped every grant that named it.
--
-- `roles.machine_name` is the identity (lowercase letters, digits and
-- underscores; unique among the network's roles and among each site's own;
-- immutable, which a trigger enforces whatever writes it). The existing `name`
-- column stays and is the label of a network role, `local_name` the label of a
-- site's role, so no column is dropped. The built in roles are `anonymous` and
-- `authenticated`.
--
-- Every stored reference to a role by its old name is rewritten to the
-- machine name: group type role mappings, the upload limits, the AI token
-- budgets, the per role rate limits and tile visibility. A role found under
-- the name of a built in one ("authenticated", "Authenticated User") is merged
-- into the built in role with its grants and assignments kept; the AI budget
-- page used to list a pseudo role `authenticated` beside the real
-- `authenticated user`, which is where the second row came from.
--
-- This file rewrites what the previous release reads by label, so it is named
-- `_incompatible_`: an older binary refuses to start on this schema and the
-- upgrade needs the planned downtime `UPGRADING.md` describes.

ALTER TABLE roles ADD COLUMN IF NOT EXISTS machine_name VARCHAR(255) NULL;

-- A label as a machine name: lowercase, every run of other characters one
-- underscore, none at either end. `models::role::machine_name_from_label`
-- applies the same rule.
CREATE OR REPLACE FUNCTION role_machine_name_slug(label TEXT) RETURNS TEXT
LANGUAGE sql IMMUTABLE AS $$
    SELECT COALESCE(
        NULLIF(trim(BOTH '_' FROM left(
            trim(BOTH '_' FROM regexp_replace(lower(label), '[^a-z0-9]+', '_', 'g')), 56)), ''),
        'role')
$$;

-- 1. The built in roles.
UPDATE roles SET machine_name = 'anonymous'
 WHERE id = '00000000-0000-0000-0000-000000000001';
UPDATE roles SET machine_name = 'authenticated'
 WHERE id = '00000000-0000-0000-0000-000000000002';

-- Labels of the roles step 2 merges away, so a stored reference to one of them
-- still lands on the built in role it was merged into.
CREATE TEMPORARY TABLE role_merged (label TEXT PRIMARY KEY, machine TEXT NOT NULL)
    ON COMMIT DROP;

-- 2. Merge any other network role that is the built in role under another
-- name into it, keeping every assignment and grant.
DO $$
DECLARE
    dup RECORD;
    target UUID;
BEGIN
    FOR dup IN
        SELECT id, name, role_machine_name_slug(name) AS slug FROM roles
        WHERE tenant_id IS NULL
          AND id NOT IN ('00000000-0000-0000-0000-000000000001',
                         '00000000-0000-0000-0000-000000000002')
          AND role_machine_name_slug(name) IN
              ('anonymous', 'authenticated', 'anonymous_user', 'authenticated_user')
    LOOP
        target := CASE WHEN dup.slug LIKE 'anonymous%'
                       THEN '00000000-0000-0000-0000-000000000001'::uuid
                       ELSE '00000000-0000-0000-0000-000000000002'::uuid END;
        -- A role holding grants the built in one lacks is not merged: that
        -- would give every signed in or anonymous user what only its holders
        -- have. It stays a role of its own and step 3 gives it a suffixed name.
        -- Its members are signed in accounts, which keep what it grants only if
        -- the authenticated role grants it too, so that is required as well when
        -- the target is the anonymous role. Members are never copied to the
        -- built in role: every signed in account holds the authenticated role
        -- already, and the anonymous role's grants are never a signed in
        -- account's.
        IF EXISTS (SELECT 1 FROM role_permissions p
                   WHERE p.role_id = dup.id
                     AND (NOT EXISTS (SELECT 1 FROM role_permissions t
                                      WHERE t.role_id = target AND t.permission = p.permission)
                          OR NOT EXISTS (SELECT 1 FROM role_permissions a
                                         WHERE a.role_id = '00000000-0000-0000-0000-000000000002'
                                           AND a.permission = p.permission))) THEN
            RAISE NOTICE 'role % not merged: it holds grants the built in roles lack', dup.name;
            CONTINUE;
        END IF;
        -- Nor is a role that someone holds: on a site an assigned role grants
        -- all it holds, while the built in authenticated role grants there only
        -- what no site role may hold, the rest being the site's own to give
        -- or withdraw.
        IF EXISTS (SELECT 1 FROM user_roles ur WHERE ur.role_id = dup.id)
           AND EXISTS (SELECT 1 FROM role_permissions p
                       WHERE p.role_id = dup.id AND site_implicit_role_may_hold(p.permission)) THEN
            RAISE NOTICE 'role % not merged: it is held, and holds grants a site may have removed from its own authenticated role', dup.name;
            CONTINUE;
        END IF;
        -- Nor is a role that a group role is mapped from alone: the mapping
        -- would then match every signed in or anonymous account, not the
        -- role's holders. A mapping that already names the built in role
        -- loses nothing.
        IF EXISTS (SELECT 1 FROM group_type gt,
                          jsonb_array_elements(CASE WHEN jsonb_typeof(gt.config -> 'roles') = 'array'
                                                    THEN gt.config -> 'roles' ELSE '[]'::jsonb END) AS gr
                   WHERE jsonb_typeof(gr -> 'site_roles') = 'array'
                     AND (gr -> 'site_roles') ? dup.name
                     AND NOT ((gr -> 'site_roles') ?| ARRAY[
                              CASE WHEN target = '00000000-0000-0000-0000-000000000001'::uuid
                                   THEN 'anonymous' ELSE 'authenticated' END,
                              (SELECT name FROM roles WHERE id = target)])) THEN
            RAISE NOTICE 'role % not merged: a group role is mapped from it alone', dup.name;
            CONTINUE;
        END IF;
        INSERT INTO role_merged (label, machine)
            VALUES (dup.name, CASE WHEN dup.slug LIKE 'anonymous%' THEN 'anonymous' ELSE 'authenticated' END)
            ON CONFLICT DO NOTHING;
        RAISE NOTICE 'role % merged into %', dup.name, target;
        DELETE FROM roles WHERE id = dup.id;
    END LOOP;
END $$;

-- 3. A machine name for every other role, from its label, made unique with a
-- numeric suffix in creation order. Network roles first, then each site's.
DO $$
DECLARE
    r RECORD;
    base TEXT;
    candidate TEXT;
    n INT;
BEGIN
    FOR r IN
        SELECT id, tenant_id, COALESCE(local_name, name) AS label, local_name
        FROM roles
        WHERE machine_name IS NULL
        ORDER BY tenant_id NULLS FIRST,
                 (local_name IN ('anonymous user', 'authenticated user')) DESC NULLS LAST,
                 (COALESCE(local_name, name) = 'system') DESC,
                 created, id
    LOOP
        base := CASE r.local_name
                    WHEN 'anonymous user' THEN 'anonymous'
                    WHEN 'authenticated user' THEN 'authenticated'
                    ELSE role_machine_name_slug(r.label) END;
        candidate := base;
        n := 1;
        WHILE EXISTS (SELECT 1 FROM roles o
                      WHERE o.machine_name = candidate
                        AND o.tenant_id IS NOT DISTINCT FROM r.tenant_id)
              OR (r.tenant_id IS NULL AND candidate IN ('anonymous', 'authenticated'))
              OR (r.tenant_id IS NOT NULL AND candidate IN ('anonymous', 'authenticated')
                  AND r.local_name IS DISTINCT FROM
                      (CASE candidate WHEN 'anonymous' THEN 'anonymous user'
                                      ELSE 'authenticated user' END))
        LOOP
            n := n + 1;
            candidate := base || '_' || n;
        END LOOP;
        UPDATE roles SET machine_name = candidate WHERE id = r.id;
        RAISE NOTICE 'role % (%): machine name %', r.label, r.id, candidate;
    END LOOP;
END $$;

CREATE UNIQUE INDEX IF NOT EXISTS roles_network_machine_name
    ON roles (machine_name) WHERE tenant_id IS NULL;
CREATE UNIQUE INDEX IF NOT EXISTS roles_site_machine_name
    ON roles (tenant_id, machine_name) WHERE tenant_id IS NOT NULL;

-- 4. Rewrite every stored reference from the label to the machine name.
-- `role_ref_machine`: the machine name of the role `ref` names for `t`, the
-- site's own role of that label first, then the network's, else `ref` itself
-- (a name that is not a role, or already a machine name).
CREATE FUNCTION role_ref_machine(t UUID, ref TEXT, pseudo BOOLEAN) RETURNS TEXT
LANGUAGE sql STABLE AS $$
    SELECT COALESCE(
        -- The AI budget page's invented "authenticated" entry (`pseudo`) means
        -- the real built in role even when a retained network role is labelled
        -- "authenticated"; any other reference to that label means the retained
        -- role, which has its own suffixed machine name.
        CASE WHEN pseudo AND ref IN ('anonymous', 'authenticated') THEN ref END,
        (SELECT machine_name FROM roles WHERE tenant_id = t AND local_name = ref),
        (SELECT machine_name FROM roles WHERE tenant_id IS NULL AND name = ref),
        (SELECT machine_name FROM roles WHERE tenant_id IS NULL AND machine_name = ref),
        (SELECT machine FROM role_merged WHERE label = ref),
        CASE ref WHEN 'anonymous user' THEN 'anonymous'
                 WHEN 'authenticated user' THEN 'authenticated' END,
        ref)
$$;

CREATE FUNCTION role_ref_array(t UUID, arr JSONB) RETURNS JSONB
LANGUAGE sql STABLE AS $$
    SELECT CASE WHEN arr IS NULL OR jsonb_typeof(arr) <> 'array' THEN arr
        ELSE COALESCE((
            SELECT jsonb_agg(to_jsonb(m) ORDER BY first) FROM (
                SELECT m, min(ord) AS first FROM (
                    SELECT role_ref_machine(t, e.value, false) AS m, e.ord
                    FROM jsonb_array_elements_text(arr) WITH ORDINALITY AS e(value, ord)
                ) mapped GROUP BY m ORDER BY first
            ) deduped), '[]'::jsonb) END
$$;

-- Two entries that become one keep the more generous limit (`0` is unlimited
-- where `zero_unlimited`, a budget; an upload limit of `null` sets nothing).
CREATE FUNCTION role_ref_merge(a JSONB, b JSONB, zero_unlimited BOOLEAN) RETURNS JSONB
LANGUAGE sql IMMUTABLE AS $$
    SELECT CASE
        WHEN a IS NULL OR a = 'null'::jsonb THEN b
        WHEN b IS NULL OR b = 'null'::jsonb THEN a
        WHEN jsonb_typeof(a) <> 'number' OR jsonb_typeof(b) <> 'number' THEN b
        WHEN zero_unlimited AND (a = '0'::jsonb OR b = '0'::jsonb) THEN '0'::jsonb
        WHEN (a #>> '{}')::numeric >= (b #>> '{}')::numeric THEN a
        ELSE b END
$$;

CREATE FUNCTION role_ref_rekey(t UUID, obj JSONB, zero_unlimited BOOLEAN) RETURNS JSONB
LANGUAGE plpgsql STABLE AS $$
DECLARE
    result JSONB := '{}'::jsonb;
    k TEXT;
    v JSONB;
    nk TEXT;
BEGIN
    IF obj IS NULL OR jsonb_typeof(obj) <> 'object' THEN
        RETURN obj;
    END IF;
    FOR k, v IN SELECT * FROM jsonb_each(obj) LOOP
        nk := role_ref_machine(t, k, zero_unlimited);
        IF result ? nk THEN
            v := role_ref_merge(result -> nk, v, zero_unlimited);
        END IF;
        result := jsonb_set(result, ARRAY[nk], v, true);
    END LOOP;
    RETURN result;
END;
$$;

-- Group types: the site roles each group role is mapped from.
UPDATE group_type gt SET config = jsonb_set(gt.config, '{roles}', (
    SELECT COALESCE(jsonb_agg(
        CASE WHEN r ? 'site_roles'
             THEN jsonb_set(r, '{site_roles}',
                            role_ref_array(COALESCE(gt.tenant_id, '00000000-0000-0000-0000-000000000000'::uuid),
                                           r -> 'site_roles'))
             ELSE r END), '[]'::jsonb)
    FROM jsonb_array_elements(gt.config -> 'roles') AS r))
WHERE jsonb_typeof(gt.config -> 'roles') = 'array';

-- Upload limits: `roles` is keyed by role.
UPDATE site_config SET value = jsonb_set(value, '{roles}',
        role_ref_rekey(tenant_id, value -> 'roles', false))
WHERE key = 'upload_limits' AND jsonb_typeof(value -> 'roles') = 'object';

-- AI token budgets: `defaults` is provider, then role.
UPDATE site_config sc SET value = jsonb_set(sc.value, '{defaults}', (
    SELECT COALESCE(jsonb_object_agg(p.key, role_ref_rekey(sc.tenant_id, p.value, true)),
                    '{}'::jsonb)
    FROM jsonb_each(sc.value -> 'defaults') AS p))
WHERE key = 'ai_token_budgets' AND jsonb_typeof(value -> 'defaults') = 'object';

-- Rate limits: `rate_limit.<bucket>.<role key>` is one entry per role. The
-- old key was the label folded to lower case with runs of other characters as
-- one underscore, in full, so a long label keeps its whole key and two labels
-- ("Content Editor", "content-editor") can share one; every role the old key
-- matched gets its own entry under its machine name.
DO $$
DECLARE
    e RECORD;
    r RECORD;
BEGIN
    FOR e IN
        SELECT tenant_id, key, value,
               split_part(key, '.', 2) AS bucket, split_part(key, '.', 3) AS role
        FROM site_config
        WHERE key LIKE 'rate\_limit.%.%' AND split_part(key, '.', 4) = ''
    LOOP
        FOR r IN
            SELECT machine_name FROM roles
            WHERE (tenant_id IS NOT DISTINCT FROM e.tenant_id
                   AND trim(BOTH '_' FROM regexp_replace(
                           lower(COALESCE(local_name, name)), '[^a-z0-9]+', '_', 'g')) = e.role)
               OR (e.tenant_id IS NOT NULL AND tenant_id IS NULL
                   AND trim(BOTH '_' FROM regexp_replace(
                           lower(name), '[^a-z0-9]+', '_', 'g')) = e.role
                   AND NOT EXISTS (SELECT 1 FROM roles b
                                   WHERE b.tenant_id = e.tenant_id
                                     AND trim(BOTH '_' FROM regexp_replace(
                                           lower(COALESCE(b.local_name, b.name)),
                                           '[^a-z0-9]+', '_', 'g')) = e.role))
        LOOP
            IF r.machine_name <> e.role THEN
                INSERT INTO site_config (tenant_id, key, value)
                    VALUES (e.tenant_id, 'rate_limit.' || e.bucket || '.' || r.machine_name, e.value)
                    ON CONFLICT (tenant_id, key) DO UPDATE
                    SET value = CASE WHEN jsonb_typeof(site_config.value) = 'number'
                                          AND jsonb_typeof(EXCLUDED.value) = 'number'
                                          AND (EXCLUDED.value #>> '{}')::numeric
                                              > (site_config.value #>> '{}')::numeric
                                     THEN EXCLUDED.value ELSE site_config.value END;
            END IF;
        END LOOP;
        -- The old key is dropped unless it is itself a machine name.
        IF NOT EXISTS (SELECT 1 FROM roles
                       WHERE machine_name = e.role
                         AND (tenant_id IS NOT DISTINCT FROM e.tenant_id OR tenant_id IS NULL)) THEN
            DELETE FROM site_config WHERE tenant_id IS NOT DISTINCT FROM e.tenant_id AND key = e.key;
        END IF;
    END LOOP;
END $$;

-- Tiles: `visibility.roles` lists the roles a tile is shown to.
UPDATE tile SET visibility = jsonb_set(visibility, '{roles}',
        role_ref_array(tenant_id, visibility -> 'roles'))
WHERE jsonb_typeof(visibility -> 'roles') = 'array';

DROP FUNCTION role_ref_rekey(UUID, JSONB, BOOLEAN);
DROP FUNCTION role_ref_merge(JSONB, JSONB, BOOLEAN);
DROP FUNCTION role_ref_array(UUID, JSONB);
DROP FUNCTION role_ref_machine(UUID, TEXT, BOOLEAN);

-- 5. A role inserted from now on, by any code (the previous release writes no
-- machine name), gets one derived from its label, unique in its scope.
CREATE OR REPLACE FUNCTION roles_default_machine_name() RETURNS trigger
LANGUAGE plpgsql AS $$
DECLARE
    base TEXT;
    candidate TEXT;
    n INT := 1;
BEGIN
    IF NEW.machine_name IS NOT NULL THEN
        RETURN NEW;
    END IF;
    -- A site's implicit roles are seeded by the function of the release that
    -- inserted the site, which may write no machine name: the two are known by
    -- the built in machine names.
    base := CASE WHEN NEW.tenant_id IS NOT NULL AND NEW.local_name = 'anonymous user'
                 THEN 'anonymous'
                 WHEN NEW.tenant_id IS NOT NULL AND NEW.local_name = 'authenticated user'
                 THEN 'authenticated'
                 ELSE role_machine_name_slug(COALESCE(NEW.local_name, NEW.name)) END;
    candidate := base;
    WHILE EXISTS (SELECT 1 FROM roles o
                  WHERE o.machine_name = candidate
                    AND o.tenant_id IS NOT DISTINCT FROM NEW.tenant_id)
          OR (candidate IN ('anonymous', 'authenticated')
              AND NEW.id NOT IN ('00000000-0000-0000-0000-000000000001',
                                 '00000000-0000-0000-0000-000000000002')
              AND (NEW.tenant_id IS NULL OR NEW.local_name IS DISTINCT FROM
                   (CASE candidate WHEN 'anonymous' THEN 'anonymous user'
                                   ELSE 'authenticated user' END)))
    LOOP
        n := n + 1;
        candidate := base || '_' || n;
    END LOOP;
    NEW.machine_name := candidate;
    RETURN NEW;
END;
$$;

CREATE OR REPLACE TRIGGER roles_default_machine_name
    BEFORE INSERT ON roles
    FOR EACH ROW EXECUTE FUNCTION roles_default_machine_name();

-- A machine name is fixed once set, whatever writes the row.
CREATE OR REPLACE FUNCTION roles_machine_name_immutable() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    IF OLD.machine_name IS NOT NULL AND NEW.machine_name IS DISTINCT FROM OLD.machine_name THEN
        RAISE EXCEPTION 'the machine name of a role cannot be changed (% to %)',
            OLD.machine_name, NEW.machine_name
            USING ERRCODE = 'check_violation';
    END IF;
    RETURN NEW;
END;
$$;

CREATE OR REPLACE TRIGGER roles_machine_name_immutable
    BEFORE UPDATE ON roles
    FOR EACH ROW EXECUTE FUNCTION roles_machine_name_immutable();

-- 6. A site's implicit roles are found by machine name, so renaming their
-- label cannot lose them. The storage name (`anonymous user@<site>`) stays.
CREATE OR REPLACE FUNCTION seed_site_implicit_roles(site UUID) RETURNS VOID
LANGUAGE plpgsql AS $$
DECLARE
    implicit RECORD;
    site_role UUID;
BEGIN
    IF site = '0193a5a0-0001-7000-8000-000000000001' THEN
        RETURN;
    END IF;
    FOR implicit IN
        SELECT * FROM (VALUES
            ('anonymous', 'anonymous user', '00000000-0000-0000-0000-000000000001'::uuid),
            ('authenticated', 'authenticated user', '00000000-0000-0000-0000-000000000002'::uuid)
        ) AS v (machine_name, local_name, network_role)
    LOOP
        INSERT INTO roles (id, name, tenant_id, local_name, machine_name)
        VALUES (gen_random_uuid(), implicit.local_name || '@' || site::text, site,
                implicit.local_name, implicit.machine_name)
        ON CONFLICT DO NOTHING;
        SELECT id INTO site_role FROM roles
        WHERE tenant_id = site AND machine_name = implicit.machine_name;
        IF site_role IS NULL THEN
            RAISE EXCEPTION 'the role name %@% is taken by a network role', implicit.local_name, site
                USING ERRCODE = 'unique_violation';
        END IF;
        INSERT INTO role_permissions (role_id, permission)
        SELECT site_role, rp.permission
        FROM role_permissions rp
        WHERE rp.role_id = implicit.network_role
          AND site_implicit_role_may_hold(rp.permission)
        ON CONFLICT DO NOTHING;
    END LOOP;
END;
$$;

-- 7. The `system` role background work acts with is found by its machine name,
-- on the network and on each site, never by its label. The network role keeps
-- the guards `20261231003202_service_account_protection.sql` gave it (no
-- delete, no rename, no move), now keyed on the machine name. Step 3 gave the role the
-- migration of `20261231003201_principals.sql` seeded the machine name
-- `system` before any other role whose label reads the same.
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
            taken := wanted;
            n := 1;
            WHILE EXISTS (SELECT 1 FROM users WHERE tenant_id = tenant AND LOWER(name) = LOWER(taken)) LOOP
                taken := wanted || ' (service' || CASE WHEN n = 1 THEN '' ELSE ' ' || n::text END || ')';
                n := n + 1;
            END LOOP;
            INSERT INTO users (id, name, pass, mail, is_admin, status, tenant_id, service_kind)
            VALUES (gen_random_uuid(), taken, '', '', FALSE, 0, tenant, kind);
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

CREATE OR REPLACE FUNCTION grant_system_create(item_type TEXT) RETURNS VOID
LANGUAGE plpgsql AS $$
BEGIN
    -- A site's deletion takes this lock alone (tenant_delete_waits_for_grants
    -- below) before it locks any row, so a type made while sites are deleted
    -- waits for the deletion, or the deletion for it, and neither deadlocks on
    -- the site `system` roles they both lock.
    PERFORM pg_advisory_xact_lock_shared(96, 1);
    INSERT INTO role_permissions (role_id, permission)
    SELECT r.id, 'create ' || item_type || ' content'
    FROM roles r
    WHERE r.machine_name = 'system'
      AND (r.tenant_id IS NULL
           OR site_implicit_role_may_hold('create ' || item_type || ' content'))
    FOR KEY SHARE OF r
    ON CONFLICT DO NOTHING;
END;
$$;

-- The other side of grant_system_create's lock: a statement deleting sites
-- first waits for every type being made to commit, and a type made meanwhile
-- waits for the deletion. Taken once per statement, before any row is locked.
CREATE OR REPLACE FUNCTION tenant_delete_waits_for_grants() RETURNS trigger
LANGUAGE plpgsql AS $fn$
BEGIN
    PERFORM pg_advisory_xact_lock(96, 1);
    RETURN NULL;
END;
$fn$;

CREATE OR REPLACE TRIGGER tenant_delete_waits_for_grants
    BEFORE DELETE ON tenant
    FOR EACH STATEMENT EXECUTE FUNCTION tenant_delete_waits_for_grants();

CREATE OR REPLACE FUNCTION item_type_revoke_system_create() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    DELETE FROM role_permissions rp
    USING roles r
    WHERE rp.role_id = r.id
      AND rp.permission = 'create ' || OLD.type || ' content'
      AND r.machine_name = 'system';
    RETURN NULL;
END;
$$;

CREATE OR REPLACE FUNCTION protect_system_role_assignment() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    IF EXISTS (SELECT 1 FROM users u WHERE u.id = OLD.user_id AND u.service_kind = 'system')
       AND EXISTS (SELECT 1 FROM roles r WHERE r.id = OLD.role_id
                   AND r.machine_name = 'system' AND r.tenant_id IS NULL) THEN
        RAISE EXCEPTION 'cannot remove the system role from the system account'
            USING ERRCODE = 'check_violation';
    END IF;
    RETURN OLD;
END;
$$;

CREATE OR REPLACE FUNCTION protect_system_role() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    IF current_setting('trovato.role_rekey', true) IS NOT DISTINCT FROM 'on' THEN
        IF TG_OP = 'DELETE' THEN
            RETURN OLD;
        END IF;
        RETURN NEW;
    END IF;
    IF OLD.tenant_id IS NULL AND OLD.machine_name = 'system' THEN
        IF TG_OP = 'DELETE' THEN
            RAISE EXCEPTION 'cannot delete the system role: background work acts with it'
                USING ERRCODE = 'check_violation';
        END IF;
        IF NEW.name IS DISTINCT FROM OLD.name OR NEW.tenant_id IS DISTINCT FROM OLD.tenant_id THEN
            RAISE EXCEPTION 'cannot rename or move the system role: background work acts with it'
                USING ERRCODE = 'check_violation';
        END IF;
    END IF;
    IF TG_OP = 'DELETE' THEN
        RETURN OLD;
    END IF;
    RETURN NEW;
END;
$$;
