-- Every account belongs to one tenant (BG56).
--
-- An account is a blog's own, or the network's. It signs in on that tenant's
-- host only, its name and address are unique within that tenant, and it is
-- referenced from that tenant's rows only, so a blog can move to another
-- install with its accounts and no row of another tenant behind them.
--
-- `users.tenant_id` names the tenant, the default tenant (the network's own
-- site) for every account that exists now until the rules below move one. A
-- single site install keeps every account on the default tenant. The previous
-- release never reads the column and its inserts take the default.
--
-- Where each existing account goes:
--   * an operator (`is_admin`, a network role in `user_roles`), the
--     anonymous account, and an account no blog references: the default
--     tenant (kept);
--   * an account referenced (a membership other than the seeded default one,
--     a blog role, an item, revision or comment it authored, a file it owns,
--     a config revision it wrote) on exactly one blog and not on the default
--     tenant: that blog (moved);
--   * an account referenced on several tenants: it stays on the default
--     tenant when it is referenced there, else on the tenant with the most
--     references (the lowest tenant id on a tie); every other tenant it is
--     referenced on gets a copy with a new id (same name, display name,
--     address, status, language and data; no password, no sessions, no
--     tokens, no passkeys) and that tenant's references are repointed to it
--     (split).
-- The counts are printed as a notice when the migration runs.
--
-- trovato:contract 0.106.0: the install wide keys `idx_users_name_unique` and `idx_users_mail_unique` are no longer named by this tree; a split would be refused by them, and the previous release only reads through them

DROP INDEX IF EXISTS idx_users_name_unique;
DROP INDEX IF EXISTS idx_users_mail_unique;

ALTER TABLE users ADD COLUMN IF NOT EXISTS tenant_id UUID NOT NULL
    DEFAULT '0193a5a0-0001-7000-8000-000000000001'
    REFERENCES tenant(id) ON DELETE CASCADE;

CREATE UNIQUE INDEX IF NOT EXISTS idx_users_name_unique ON users (tenant_id, LOWER(name));
CREATE UNIQUE INDEX IF NOT EXISTS idx_users_mail_unique ON users (tenant_id, LOWER(mail)) WHERE mail != '';
CREATE INDEX IF NOT EXISTS idx_users_tenant ON users (tenant_id);

DO $migrate$
DECLARE
    net CONSTANT uuid := '0193a5a0-0001-7000-8000-000000000001';
    n_kept bigint;
    n_moved bigint;
    n_split bigint;
BEGIN
    -- Every reference an account has, with the tenant it is on. The seeded
    -- default membership row of every account is not a reference.
    CREATE TEMP TABLE bg56_refs ON COMMIT DROP AS
    SELECT user_id, tenant_id, count(*) AS n FROM (
        SELECT user_id, tenant_id FROM user_tenant WHERE tenant_id <> net
        UNION ALL SELECT user_id, tenant_id FROM user_tenant_role
        UNION ALL SELECT author_id, tenant_id FROM item
        UNION ALL SELECT author_id, tenant_id FROM item_revision
        UNION ALL SELECT author_id, tenant_id FROM comment
        UNION ALL SELECT owner_id, tenant_id FROM file_managed
        UNION ALL SELECT author_id, tenant_id FROM config_revision
    ) r
    WHERE user_id IS NOT NULL AND user_id <> '00000000-0000-0000-0000-000000000000'::uuid
    GROUP BY user_id, tenant_id;
    CREATE INDEX ON bg56_refs (user_id);
    ANALYZE bg56_refs;

    -- Where each account that has a reference stays.
    CREATE TEMP TABLE bg56_home ON COMMIT DROP AS
    SELECT u.id AS user_id,
           CASE
               WHEN u.id = '00000000-0000-0000-0000-000000000000'::uuid THEN net
               WHEN u.is_admin OR EXISTS (SELECT 1 FROM user_roles ur WHERE ur.user_id = u.id) THEN net
               WHEN EXISTS (SELECT 1 FROM bg56_refs r WHERE r.user_id = u.id AND r.tenant_id = net) THEN net
               ELSE (SELECT r.tenant_id FROM bg56_refs r WHERE r.user_id = u.id
                     ORDER BY r.n DESC, r.tenant_id LIMIT 1)
           END AS home
    FROM users u
    WHERE EXISTS (SELECT 1 FROM bg56_refs r WHERE r.user_id = u.id);

    UPDATE users u SET tenant_id = h.home
    FROM bg56_home h
    WHERE h.user_id = u.id AND h.home IS NOT NULL AND u.tenant_id <> h.home;
    GET DIAGNOSTICS n_moved = ROW_COUNT;

    -- A copy for each other tenant an account is referenced on.
    CREATE TEMP TABLE bg56_split ON COMMIT DROP AS
    SELECT r.user_id AS old_id, r.tenant_id, gen_random_uuid() AS new_id
    FROM bg56_refs r JOIN bg56_home h ON h.user_id = r.user_id
    WHERE r.tenant_id <> h.home;

    INSERT INTO users (id, name, pass, mail, is_admin, created, status, timezone, language,
                       data, display_name, tenant_id)
    SELECT s.new_id, u.name, '', u.mail, false, u.created, u.status, u.timezone, u.language,
           u.data, u.display_name, s.tenant_id
    FROM bg56_split s JOIN users u ON u.id = s.old_id;
    SELECT count(DISTINCT old_id) INTO n_split FROM bg56_split;

    -- Repoint each tenant's references to the copy.
    INSERT INTO user_tenant (user_id, tenant_id, is_active, created)
    SELECT s.new_id, s.tenant_id, COALESCE(ut.is_active, TRUE),
           COALESCE(ut.created, EXTRACT(EPOCH FROM NOW())::BIGINT)
    FROM bg56_split s
    LEFT JOIN user_tenant ut ON ut.user_id = s.old_id AND ut.tenant_id = s.tenant_id
    ON CONFLICT DO NOTHING;
    UPDATE user_tenant_role r SET user_id = s.new_id
    FROM bg56_split s WHERE r.user_id = s.old_id AND r.tenant_id = s.tenant_id;
    DELETE FROM user_tenant ut USING bg56_split s
    WHERE ut.user_id = s.old_id AND ut.tenant_id = s.tenant_id;
    UPDATE item i SET author_id = s.new_id
    FROM bg56_split s WHERE i.author_id = s.old_id AND i.tenant_id = s.tenant_id;
    -- Revisions are immutable but for anonymizing an author; repointing the
    -- author to the tenant's copy is the one other change, made here with the
    -- trigger off and nothing else touched.
    ALTER TABLE item_revision DISABLE TRIGGER item_revision_immutable;
    UPDATE item_revision r SET author_id = s.new_id
    FROM bg56_split s
    WHERE r.author_id = s.old_id AND r.tenant_id = s.tenant_id;
    ALTER TABLE item_revision ENABLE TRIGGER item_revision_immutable;
    UPDATE comment c SET author_id = s.new_id
    FROM bg56_split s WHERE c.author_id = s.old_id AND c.tenant_id = s.tenant_id;
    UPDATE file_managed f SET owner_id = s.new_id
    FROM bg56_split s WHERE f.owner_id = s.old_id AND f.tenant_id = s.tenant_id;
    UPDATE config_revision c SET author_id = s.new_id
    FROM bg56_split s WHERE c.author_id = s.old_id AND c.tenant_id = s.tenant_id;

    -- An external login identity (a plugin's table, when installed) follows
    -- the copy on its tenant.
    IF to_regclass('external_identity') IS NOT NULL THEN
        EXECUTE 'UPDATE external_identity e SET user_id = s.new_id
                 FROM bg56_split s WHERE e.user_id = s.old_id AND e.tenant_id = s.tenant_id';
    END IF;

    -- An account on a blog is a member of that blog, and of no other tenant.
    DELETE FROM user_tenant ut USING users u
    WHERE u.id = ut.user_id AND ut.tenant_id <> u.tenant_id;
    INSERT INTO user_tenant (user_id, tenant_id, is_active)
    SELECT u.id, u.tenant_id, TRUE FROM users u WHERE u.tenant_id <> net
    ON CONFLICT DO NOTHING;

    SELECT count(*) INTO n_kept FROM users WHERE tenant_id = net;
    RAISE NOTICE 'BG56 accounts: {"kept": %, "moved": %, "split": %}', n_kept, n_moved, n_split;
END
$migrate$;

-- The rules, from now on, for whatever writes.

-- A network role assignment holds a network account only.
CREATE OR REPLACE FUNCTION user_roles_network_account() RETURNS trigger AS $$
BEGIN
    IF NOT EXISTS (
        SELECT 1 FROM users
        WHERE id = NEW.user_id AND tenant_id = '0193a5a0-0001-7000-8000-000000000001'
    ) THEN
        RAISE EXCEPTION 'account % belongs to a blog and holds no network role', NEW.user_id
            USING ERRCODE = 'check_violation';
    END IF;
    RETURN NEW;
END;
$$ LANGUAGE plpgsql;
DROP TRIGGER IF EXISTS user_roles_network_account ON user_roles;
CREATE TRIGGER user_roles_network_account
    BEFORE INSERT OR UPDATE ON user_roles
    FOR EACH ROW EXECUTE FUNCTION user_roles_network_account();

-- A membership, and a blog role assignment, name an account of that tenant.
CREATE OR REPLACE FUNCTION user_tenant_own_account() RETURNS trigger AS $$
BEGIN
    IF NOT EXISTS (
        SELECT 1 FROM users WHERE id = NEW.user_id AND tenant_id = NEW.tenant_id
    ) THEN
        RAISE EXCEPTION 'account % does not belong to tenant %', NEW.user_id, NEW.tenant_id
            USING ERRCODE = 'check_violation';
    END IF;
    RETURN NEW;
END;
$$ LANGUAGE plpgsql;
DROP TRIGGER IF EXISTS user_tenant_own_account ON user_tenant;
CREATE TRIGGER user_tenant_own_account
    BEFORE INSERT OR UPDATE ON user_tenant
    FOR EACH ROW EXECUTE FUNCTION user_tenant_own_account();
DROP TRIGGER IF EXISTS user_tenant_role_own_account ON user_tenant_role;
CREATE TRIGGER user_tenant_role_own_account
    BEFORE INSERT OR UPDATE ON user_tenant_role
    FOR EACH ROW EXECUTE FUNCTION user_tenant_own_account();

-- Content names an author of its own tenant. The anonymous account (the nil
-- id, one row on the default tenant) is the one exception, everywhere.
CREATE OR REPLACE FUNCTION content_own_author() RETURNS trigger AS $$
DECLARE
    row_tenant uuid;
BEGIN
    IF NEW.author_id IS NULL OR NEW.author_id = '00000000-0000-0000-0000-000000000000'::uuid THEN
        RETURN NEW;
    END IF;
    row_tenant := NEW.tenant_id;
    IF NOT EXISTS (
        SELECT 1 FROM users WHERE id = NEW.author_id AND tenant_id = row_tenant
    ) THEN
        RAISE EXCEPTION 'account % does not belong to tenant %', NEW.author_id, row_tenant
            USING ERRCODE = 'check_violation';
    END IF;
    RETURN NEW;
END;
$$ LANGUAGE plpgsql;
DROP TRIGGER IF EXISTS item_own_author ON item;
CREATE TRIGGER item_own_author
    BEFORE INSERT OR UPDATE OF author_id, tenant_id ON item
    FOR EACH ROW EXECUTE FUNCTION content_own_author();
DROP TRIGGER IF EXISTS item_revision_own_author ON item_revision;
CREATE TRIGGER item_revision_own_author
    BEFORE INSERT OR UPDATE OF author_id, tenant_id ON item_revision
    FOR EACH ROW EXECUTE FUNCTION content_own_author();
DROP TRIGGER IF EXISTS comment_own_author ON comment;
CREATE TRIGGER comment_own_author
    BEFORE INSERT OR UPDATE OF author_id, tenant_id ON comment
    FOR EACH ROW EXECUTE FUNCTION content_own_author();

-- An account created on a blog is a member of that blog, whichever path
-- created it (registration, an administrator, an import, a token holder).
CREATE OR REPLACE FUNCTION users_blog_membership() RETURNS trigger AS $$
BEGIN
    IF NEW.tenant_id <> '0193a5a0-0001-7000-8000-000000000001'::uuid THEN
        INSERT INTO user_tenant (user_id, tenant_id, is_active)
        VALUES (NEW.id, NEW.tenant_id, TRUE)
        ON CONFLICT DO NOTHING;
    END IF;
    RETURN NEW;
END;
$$ LANGUAGE plpgsql;
DROP TRIGGER IF EXISTS users_blog_membership ON users;
CREATE TRIGGER users_blog_membership
    AFTER INSERT ON users
    FOR EACH ROW EXECUTE FUNCTION users_blog_membership();
