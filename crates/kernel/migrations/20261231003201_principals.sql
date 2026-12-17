-- BG95: explicit principals.
--
-- Background work acts as a real `system` service account, and the content of a
-- deleted account belongs to a real `deleted user` account. Neither is
-- identified by a special id: a column says what an account is, and a row says
-- who holds it, per tenant.
--
-- Expand only. The previous release keeps working on this schema: it still
-- writes the nil id as an author, which stays a valid row until a later
-- release drops the anonymous account (the contract step).
-- trovato:contract 0.106.0: a unique index on a column the previous release never writes (NULL on every row it creates), so its writes cannot violate it

ALTER TABLE users ADD COLUMN IF NOT EXISTS service_kind VARCHAR(16) NULL;
CREATE UNIQUE INDEX IF NOT EXISTS idx_users_service_kind
    ON users (tenant_id, service_kind) WHERE service_kind IS NOT NULL;

-- The `system` role: exactly what background work needs, derived from what the
-- cron, queue and plugin background paths do. An operator edits it like any
-- role at /admin/people/permissions.
-- A role already named `system` that someone holds, on the network or on a
-- site, would gain what background work needs: refuse, so no one gains access
-- in this migration. A site's `system` role is never assigned (its `system`
-- account holds it by being that site's), so any assignment of one is a person.
DO $$
BEGIN
    IF EXISTS (
        SELECT 1 FROM roles r JOIN user_roles ur ON ur.role_id = r.id
        WHERE r.name = 'system' AND r.tenant_id IS NULL
          AND NOT EXISTS (SELECT 1 FROM users u WHERE u.id = ur.user_id AND u.service_kind = 'system')
    ) OR EXISTS (
        SELECT 1 FROM roles r JOIN user_tenant_role utr ON utr.role_id = r.id
        WHERE r.tenant_id IS NOT NULL AND r.local_name = 'system'
    ) OR EXISTS (
        SELECT 1 FROM roles r JOIN user_roles ur ON ur.role_id = r.id
        WHERE r.tenant_id IS NOT NULL AND r.local_name = 'system'
    ) THEN
        RAISE EXCEPTION 'a role named "system" is already assigned to accounts: rename it before upgrading, the kernel keeps its own "system" role for background work';
    END IF;
END
$$;
INSERT INTO roles (id, name) VALUES (gen_random_uuid(), 'system')
    ON CONFLICT (name) DO NOTHING;
INSERT INTO role_permissions (role_id, permission)
SELECT r.id, p.permission
FROM roles r
CROSS JOIN (VALUES
    ('access content'),
    ('search content'),
    ('create content'),
    ('view any content'),
    ('create any content'),
    ('edit any content'),
    ('delete any content'),
    ('bypass group access'),
    ('publish content'),
    ('administer content'),
    ('view revisions'),
    ('delete revisions'),
    ('view latest version'),
    ('set item retention'),
    ('set item comment status'),
    ('use page builder'),
    ('use editorial transition create_new_draft'),
    ('use editorial transition publish'),
    ('use editorial transition archive'),
    ('use editorial transition archived_draft'),
    ('use editorial transition archived_published'),
    ('use filtered_html'),
    ('access files')
) AS p (permission)
WHERE r.name = 'system' AND r.tenant_id IS NULL
ON CONFLICT DO NOTHING;

-- Give `tenant` its `system` and `deleted user` accounts, and a site its
-- `system` role. Accounts are blocked and carry no password: nobody signs in
-- as them. Idempotent.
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
            INSERT INTO users (id, name, pass, mail, is_admin, status, tenant_id, service_kind)
            VALUES (gen_random_uuid(), taken, '', '', FALSE, 0, tenant, kind);
        END IF;
    END LOOP;

    SELECT id INTO sys_id FROM users WHERE tenant_id = tenant AND service_kind = 'system';
    IF tenant = net THEN
        INSERT INTO user_roles (user_id, role_id)
        SELECT sys_id, r.id FROM roles r WHERE r.name = 'system' AND r.tenant_id IS NULL
        ON CONFLICT DO NOTHING;
    ELSE
        INSERT INTO roles (id, name, tenant_id, local_name)
        VALUES (gen_random_uuid(), 'system@' || tenant::text, tenant, 'system')
        ON CONFLICT (name) DO NOTHING;
        SELECT id INTO site_role FROM roles WHERE tenant_id = tenant AND local_name = 'system';
        INSERT INTO role_permissions (role_id, permission)
        SELECT site_role, rp.permission
        FROM role_permissions rp JOIN roles n ON n.id = rp.role_id
        WHERE n.name = 'system' AND n.tenant_id IS NULL
          AND site_implicit_role_may_hold(rp.permission)
        ON CONFLICT DO NOTHING;
    END IF;
END;
$$;

CREATE OR REPLACE FUNCTION tenant_seed_principals() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    PERFORM seed_principals(NEW.id);
    RETURN NULL;
END;
$$;

CREATE OR REPLACE TRIGGER tenant_seed_principals
    AFTER INSERT ON tenant
    FOR EACH ROW EXECUTE FUNCTION tenant_seed_principals();

SELECT seed_principals(id) FROM tenant;

-- The old anonymous account row stays one release, for the previous release's
-- sake, but it is marked for what it is: a service account that no one signs in
-- as and that nothing is authored by, found by name and never by its id.
UPDATE users SET service_kind = 'anonymous'
WHERE id = '00000000-0000-0000-0000-000000000000' AND service_kind IS NULL;

-- A revision's author may be reattributed to a service account (the deleted
-- user), or away from the nil id; nothing else about a revision changes.
CREATE OR REPLACE FUNCTION prevent_item_revision_update()
RETURNS TRIGGER AS $$
BEGIN
    IF OLD.author_id <> NEW.author_id
       AND (to_jsonb(NEW) - 'author_id') = (to_jsonb(OLD) - 'author_id')
       AND (
            NEW.author_id = '00000000-0000-0000-0000-000000000000'::uuid
            OR EXISTS (SELECT 1 FROM users WHERE id = NEW.author_id AND service_kind = 'deleted')
       )
    THEN
        RETURN NEW;
    END IF;

    RAISE EXCEPTION 'item_revision rows are immutable: the only permitted update is reattributing author_id when the author''s account is deleted';
END;
$$ LANGUAGE plpgsql;

-- Rows authored by the nil id move to the account that holds them, by
-- provenance. An item with no revision at all was written by the config
-- importer (which writes none) and goes to `system`; everything else, deleted
-- accounts' content and what has no provenance, goes to `deleted user`. A row
-- belongs to its own tenant's accounts.
CREATE TEMP TABLE bg95_moved (what TEXT, target TEXT, n BIGINT) ON COMMIT DROP;
DO $$
DECLARE
    nil CONSTANT UUID := '00000000-0000-0000-0000-000000000000';
    moved BIGINT;
BEGIN
    UPDATE item i SET author_id = a.id
    FROM users a
    WHERE i.author_id = nil AND a.tenant_id = i.tenant_id AND a.service_kind = 'system'
      AND NOT EXISTS (SELECT 1 FROM item_revision r WHERE r.item_id = i.id);
    GET DIAGNOSTICS moved = ROW_COUNT;
    INSERT INTO bg95_moved VALUES ('item', 'system', moved);

    UPDATE item i SET author_id = a.id
    FROM users a
    WHERE i.author_id = nil AND a.tenant_id = i.tenant_id AND a.service_kind = 'deleted';
    GET DIAGNOSTICS moved = ROW_COUNT;
    INSERT INTO bg95_moved VALUES ('item', 'deleted user', moved);

    UPDATE item_revision r SET author_id = a.id
    FROM users a
    WHERE r.author_id = nil AND a.tenant_id = r.tenant_id AND a.service_kind = 'deleted';
    GET DIAGNOSTICS moved = ROW_COUNT;
    INSERT INTO bg95_moved VALUES ('item_revision', 'deleted user', moved);

    UPDATE comment c SET author_id = a.id
    FROM users a
    WHERE c.author_id = nil AND a.tenant_id = c.tenant_id AND a.service_kind = 'deleted';
    GET DIAGNOSTICS moved = ROW_COUNT;
    INSERT INTO bg95_moved VALUES ('comment', 'deleted user', moved);

    -- A file the config importer wrote is one an item it wrote shows.
    UPDATE file_managed f SET owner_id = a.id
    FROM users a
    WHERE f.owner_id = nil AND a.tenant_id = f.tenant_id AND a.service_kind = 'system'
      AND EXISTS (SELECT 1 FROM file_reference fr JOIN item i ON i.id = fr.item_id
                  WHERE fr.file_id = f.id AND i.author_id = a.id)
      AND NOT EXISTS (SELECT 1 FROM file_reference fr JOIN item i ON i.id = fr.item_id
                      WHERE fr.file_id = f.id AND i.author_id <> a.id);
    GET DIAGNOSTICS moved = ROW_COUNT;
    INSERT INTO bg95_moved VALUES ('file_managed', 'system', moved);

    UPDATE file_managed f SET owner_id = a.id
    FROM users a
    WHERE f.owner_id = nil AND a.tenant_id = f.tenant_id AND a.service_kind = 'deleted';
    GET DIAGNOSTICS moved = ROW_COUNT;
    INSERT INTO bg95_moved VALUES ('file_managed', 'deleted user', moved);

    UPDATE config_revision c SET author_id = a.id
    FROM users a
    WHERE c.author_id = nil AND a.tenant_id = c.tenant_id AND a.service_kind = 'system';
    GET DIAGNOSTICS moved = ROW_COUNT;
    INSERT INTO bg95_moved VALUES ('config_revision', 'system', moved);

    RAISE NOTICE 'BG95 moved: %', (SELECT string_agg(m.what || ' -> ' || m.target || ': ' || m.n::text, ', ') FROM bg95_moved m);
END;
$$;

-- The `system` role holds `create <type> content` for every content type, which
-- no fixed list can name: the item API checks it per type. A type that is made
-- later is granted by the trigger. A site's `system` role holds what a site role
-- may.
CREATE OR REPLACE FUNCTION grant_system_create(item_type TEXT) RETURNS VOID
LANGUAGE plpgsql AS $$
BEGIN
    INSERT INTO role_permissions (role_id, permission)
    SELECT r.id, 'create ' || item_type || ' content'
    FROM roles r
    WHERE (r.tenant_id IS NULL AND r.name = 'system')
       OR (r.tenant_id IS NOT NULL AND r.local_name = 'system'
           AND site_implicit_role_may_hold('create ' || item_type || ' content'))
    FOR KEY SHARE OF r
    ON CONFLICT DO NOTHING;
END;
$$;

CREATE OR REPLACE FUNCTION item_type_grant_system_create() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    PERFORM grant_system_create(NEW.type);
    RETURN NULL;
END;
$$;

CREATE OR REPLACE TRIGGER item_type_grant_system_create
    AFTER INSERT ON item_type
    FOR EACH ROW EXECUTE FUNCTION item_type_grant_system_create();

SELECT grant_system_create(type) FROM item_type;

-- A deleted type takes the `system` roles' grant for it along, so no grant is
-- left naming a type that no longer exists.
CREATE OR REPLACE FUNCTION item_type_revoke_system_create() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    DELETE FROM role_permissions rp
    USING roles r
    WHERE rp.role_id = r.id
      AND rp.permission = 'create ' || OLD.type || ' content'
      AND ((r.tenant_id IS NULL AND r.name = 'system')
           OR (r.tenant_id IS NOT NULL AND r.local_name = 'system'));
    RETURN NULL;
END;
$$;

CREATE OR REPLACE TRIGGER item_type_revoke_system_create
    AFTER DELETE ON item_type
    FOR EACH ROW EXECUTE FUNCTION item_type_revoke_system_create();
