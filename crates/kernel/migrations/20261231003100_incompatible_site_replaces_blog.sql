-- BG69: a hosted tenant is a site, not a blog. The words are Site, Group and
-- Network (docs/design/hosted-tenancy.md); "blog" stays only for the blog
-- content type. This renames every table, index, constraint, trigger and
-- function that called a site a blog, rewrites the function bodies that
-- named them, and renames the stored permission names and policy values.
--
-- Nothing older accepts the new names and nothing newer accepts the old
-- ones: no install runs Trovato in production yet, so there is no alias.
-- The file is named incompatible (docs/design/upgrades-and-probes.md,
-- section 3): the previous release refuses to start on this schema, and the
-- upgrade needs planned downtime (UPGRADING.md).

-- Tables, and the constraints and indexes named for them.
ALTER TABLE blog_item_type RENAME TO site_item_type;
ALTER TABLE site_item_type RENAME CONSTRAINT blog_item_type_pkey TO site_item_type_pkey;
ALTER TABLE site_item_type RENAME CONSTRAINT blog_item_type_tenant_id_fkey TO site_item_type_tenant_id_fkey;

ALTER TABLE blog_text_format RENAME TO site_text_format;
ALTER TABLE site_text_format RENAME CONSTRAINT blog_text_format_pkey TO site_text_format_pkey;
ALTER TABLE site_text_format RENAME CONSTRAINT blog_text_format_tenant_id_fkey TO site_text_format_tenant_id_fkey;
ALTER TABLE site_text_format RENAME CONSTRAINT blog_text_format_format_check TO site_text_format_format_check;
ALTER TABLE site_text_format RENAME CONSTRAINT blog_text_format_filter_check TO site_text_format_filter_check;

ALTER TABLE plugin_blog_policy RENAME TO plugin_site_policy;
ALTER TABLE plugin_site_policy RENAME CONSTRAINT plugin_blog_policy_pkey TO plugin_site_policy_pkey;

-- The policy a site chooses for itself: `blog_choice` becomes `site_choice`.
ALTER TABLE plugin_site_policy DROP CONSTRAINT plugin_blog_policy_policy_check;
UPDATE plugin_site_policy SET policy = 'site_choice' WHERE policy = 'blog_choice';
ALTER TABLE plugin_site_policy ADD CONSTRAINT plugin_site_policy_policy_check
    CHECK (policy IN ('site_choice', 'required', 'network_only', 'operator_assigned'));

-- Who switched a plugin on a site: the operator or the site's own role.
ALTER TABLE plugin_tenant DROP CONSTRAINT plugin_tenant_set_by_check;
UPDATE plugin_tenant SET set_by = 'site' WHERE set_by = 'blog';
ALTER TABLE plugin_tenant ADD CONSTRAINT plugin_tenant_set_by_check
    CHECK (set_by IN ('operator', 'site'));

-- Indexes.
ALTER INDEX group_type_blog_name_uq RENAME TO group_type_site_name_uq;
ALTER INDEX idx_plugin_queue_blog_claim RENAME TO idx_plugin_queue_site_claim;
ALTER INDEX import_job_blog_queued RENAME TO import_job_site_queued;
ALTER INDEX mail_outbox_blog_due RENAME TO mail_outbox_site_due;
ALTER INDEX message_outbox_blog_due RENAME TO message_outbox_site_due;
ALTER INDEX scheduled_timer_blog_due RENAME TO scheduled_timer_site_due;
ALTER INDEX scheduled_timer_owner_blog RENAME TO scheduled_timer_owner_site;

-- Triggers.
ALTER TRIGGER group_relationship_same_blog ON group_relationship RENAME TO group_relationship_same_site;
ALTER TRIGGER user_tenant_role_own_blog ON user_tenant_role RENAME TO user_tenant_role_own_site;
ALTER TRIGGER user_roles_no_blog_role ON user_roles RENAME TO user_roles_no_site_role;
ALTER TRIGGER blog_item_type_no_shadow ON site_item_type RENAME TO site_item_type_no_shadow;
ALTER TRIGGER blog_item_type_unused ON site_item_type RENAME TO site_item_type_unused;
ALTER TRIGGER blog_text_format_no_shadow ON site_text_format RENAME TO site_text_format_no_shadow;
ALTER TRIGGER blog_item_type_unique_guard ON site_item_type RENAME TO site_item_type_unique_guard;
ALTER TRIGGER users_blog_membership ON users RENAME TO users_site_membership;

-- Functions: renamed, then their bodies rewritten, since a body names the
-- tables and functions by text. `seed_blog_implicit_roles` takes a parameter
-- named for a blog, which CREATE OR REPLACE cannot rename, so it is dropped
-- and made again (its one caller, below, is made again after it).
ALTER FUNCTION blog_item_type_no_shadow() RENAME TO site_item_type_no_shadow;
ALTER FUNCTION blog_text_format_no_shadow() RENAME TO site_text_format_no_shadow;
ALTER FUNCTION group_relationship_same_blog() RENAME TO group_relationship_same_site;
ALTER FUNCTION user_tenant_role_own_blog() RENAME TO user_tenant_role_own_site;
ALTER FUNCTION user_roles_no_blog_role() RENAME TO user_roles_no_site_role;
ALTER FUNCTION users_blog_membership() RENAME TO users_site_membership;
ALTER FUNCTION blog_implicit_role_may_hold(TEXT) RENAME TO site_implicit_role_may_hold;
DROP FUNCTION seed_blog_implicit_roles(UUID);

CREATE OR REPLACE FUNCTION site_item_type_no_shadow()
 RETURNS trigger
 LANGUAGE plpgsql
AS $function$
BEGIN
    PERFORM pg_advisory_xact_lock(hashtext('item_type:' || NEW.type));
    IF TG_TABLE_NAME = 'site_item_type' THEN
        IF EXISTS (SELECT 1 FROM item_type WHERE type = NEW.type) THEN
            RAISE EXCEPTION 'item type % is a network type', NEW.type
                USING ERRCODE = 'unique_violation';
        END IF;
    ELSE
        IF EXISTS (SELECT 1 FROM site_item_type WHERE type = NEW.type) THEN
            RAISE EXCEPTION 'item type % is a site''s own type', NEW.type
                USING ERRCODE = 'unique_violation';
        END IF;
    END IF;
    RETURN NEW;
END;
$function$;

CREATE OR REPLACE FUNCTION site_text_format_no_shadow()
 RETURNS trigger
 LANGUAGE plpgsql
AS $function$
BEGIN
    PERFORM pg_advisory_xact_lock(hashtext('text_format:' || NEW.format));
    IF TG_TABLE_NAME = 'site_text_format' THEN
        IF EXISTS (SELECT 1 FROM text_format WHERE format = NEW.format) THEN
            RAISE EXCEPTION 'text format % is a network format', NEW.format
                USING ERRCODE = 'unique_violation';
        END IF;
    ELSIF EXISTS (SELECT 1 FROM site_text_format WHERE format = NEW.format) THEN
        RAISE EXCEPTION 'text format % is a site''s own format', NEW.format
            USING ERRCODE = 'unique_violation';
    END IF;
    RETURN NEW;
END;
$function$;

CREATE OR REPLACE FUNCTION item_type_unused()
 RETURNS trigger
 LANGUAGE plpgsql
AS $function$
BEGIN
    IF TG_OP = 'UPDATE' AND NEW.type IS NOT DISTINCT FROM OLD.type THEN
        RETURN NULL;
    END IF;
    IF TG_TABLE_NAME = 'site_item_type' THEN
        -- A site deleted with its types takes its items in the same statement.
        IF EXISTS (SELECT 1 FROM tenant WHERE id = OLD.tenant_id)
           AND EXISTS (SELECT 1 FROM item WHERE type = OLD.type AND tenant_id = OLD.tenant_id) THEN
            RAISE EXCEPTION 'items of type % still exist', OLD.type
                USING ERRCODE = 'foreign_key_violation';
        END IF;
    ELSIF EXISTS (SELECT 1 FROM item WHERE type = OLD.type) THEN
        RAISE EXCEPTION 'items of type % still exist', OLD.type
            USING ERRCODE = 'foreign_key_violation';
    END IF;
    RETURN NULL;
END;
$function$;

CREATE OR REPLACE FUNCTION group_type_no_shadow()
 RETURNS trigger
 LANGUAGE plpgsql
AS $function$
BEGIN
    PERFORM pg_advisory_xact_lock(hashtext('group_type:' || NEW.machine_name));
    IF NEW.tenant_id IS NOT NULL AND EXISTS (
        SELECT 1 FROM group_type
        WHERE machine_name = NEW.machine_name AND tenant_id IS NULL
    ) THEN
        RAISE EXCEPTION 'group type % is a network type', NEW.machine_name
            USING ERRCODE = 'unique_violation';
    END IF;
    IF NEW.tenant_id IS NULL AND EXISTS (
        SELECT 1 FROM group_type
        WHERE machine_name = NEW.machine_name AND tenant_id IS NOT NULL
    ) THEN
        RAISE EXCEPTION 'group type % is owned by a site', NEW.machine_name
            USING ERRCODE = 'unique_violation';
    END IF;
    RETURN NEW;
END;
$function$;

CREATE OR REPLACE FUNCTION item_type_known()
 RETURNS trigger
 LANGUAGE plpgsql
AS $function$
BEGIN
    -- FOR KEY SHARE, as the foreign key took it: a concurrent delete of the
    -- type waits for this transaction, and its own check then sees this item.
    PERFORM 1 FROM item_type WHERE type = NEW.type FOR KEY SHARE;
    IF NOT FOUND THEN
        PERFORM 1 FROM site_item_type
            WHERE type = NEW.type AND tenant_id = NEW.tenant_id FOR KEY SHARE;
    END IF;
    IF NOT FOUND THEN
        RAISE EXCEPTION 'item type % is not a type of this site', NEW.type
            USING ERRCODE = 'foreign_key_violation';
    END IF;
    RETURN NEW;
END;
$function$;

CREATE OR REPLACE FUNCTION item_unique_definition_guard()
 RETURNS trigger
 LANGUAGE plpgsql
AS $function$
DECLARE
    site UUID;
    old_settings JSONB;
    old_type TEXT;
    new_rules JSONB;
    old_rules JSONB;
    stored_rules JSONB;
    field TEXT;
    locked BOOLEAN := false;
BEGIN
    IF TG_TABLE_NAME = 'site_item_type' THEN
        site := NEW.tenant_id;
    END IF;
    -- What the row held. An upsert (`INSERT ... ON CONFLICT DO UPDATE`, as a
    -- config import and a plugin's declaration write a type) fires this for
    -- the insert first, with no OLD: the stored row is the one it replaces.
    IF TG_OP = 'UPDATE' THEN
        old_settings := OLD.settings;
        old_type := OLD.type;
    ELSIF site IS NULL THEN
        SELECT t.settings, t.type INTO old_settings, old_type
        FROM item_type t WHERE t.type = NEW.type;
    ELSE
        SELECT t.settings, t.type INTO old_settings, old_type
        FROM site_item_type t WHERE t.tenant_id = site AND t.type = NEW.type;
    END IF;
    new_rules := item_unique_rules(NEW.settings);
    old_rules := CASE WHEN old_type = NEW.type THEN item_unique_rules(old_settings)
                      ELSE '{}'::jsonb END;

    FOR field IN SELECT jsonb_object_keys(new_rules) LOOP
        CONTINUE WHEN old_rules -> field = new_rules -> field;
        IF NOT locked THEN
            PERFORM pg_advisory_xact_lock(hashtext('item_unique:' || NEW.type));
            locked := true;
        END IF;
        IF EXISTS (
            SELECT 1 FROM item i
            WHERE i.type = NEW.type AND (site IS NULL OR i.tenant_id = site)
              AND COALESCE(i.fields -> field, 'null'::jsonb)
                  NOT IN ('null'::jsonb, '""'::jsonb, '[]'::jsonb)
        ) OR EXISTS (
            SELECT 1 FROM stage_item_revision p
            JOIN item i ON i.id = p.item_id
            JOIN item_revision r ON r.id = p.revision_id
            WHERE i.type = NEW.type AND (site IS NULL OR i.tenant_id = site)
              AND COALESCE(r.fields -> field, 'null'::jsonb)
                  NOT IN ('null'::jsonb, '""'::jsonb, '[]'::jsonb)
        ) THEN
            RAISE EXCEPTION
                'field ''%'' of type ''%'' already holds values: unique can be turned on, or its rule changed, only for a field with none until the backfill that checks existing values comes (BG11p4b)',
                field, NEW.type
                USING ERRCODE = 'check_violation';
        END IF;
    END LOOP;

    -- On the insert half of an upsert the update half follows and does this
    -- with the same rows; a plain insert of a new type has nothing to delete.
    IF TG_OP = 'UPDATE' THEN
        stored_rules := item_unique_rules(OLD.settings);
        DELETE FROM item_unique u
        WHERE u.item_type = OLD.type
          AND (site IS NULL OR u.tenant_id = site)
          AND stored_rules ? u.field
          AND (OLD.type IS DISTINCT FROM NEW.type
               OR (new_rules -> u.field) IS DISTINCT FROM (stored_rules -> u.field));
    END IF;
    RETURN NEW;
END;
$function$;

CREATE OR REPLACE FUNCTION group_relationship_same_site()
 RETURNS trigger
 LANGUAGE plpgsql
AS $function$
BEGIN
    IF NOT EXISTS (
        SELECT 1 FROM item g WHERE g.id = NEW.group_id AND g.tenant_id = NEW.tenant_id
    ) THEN
        RAISE EXCEPTION 'a group relationship is on its group''s site'
            USING ERRCODE = 'check_violation';
    END IF;
    IF NEW.kind = 'content' AND NOT EXISTS (
        SELECT 1 FROM item i WHERE i.id = NEW.target_id AND i.tenant_id = NEW.tenant_id
    ) THEN
        RAISE EXCEPTION 'a grouped item is on its group''s site'
            USING ERRCODE = 'check_violation';
    END IF;
    RETURN NEW;
END;
$function$;

CREATE OR REPLACE FUNCTION user_tenant_role_own_site()
 RETURNS trigger
 LANGUAGE plpgsql
AS $function$
BEGIN
    IF NOT EXISTS (
        SELECT 1 FROM roles WHERE id = NEW.role_id AND tenant_id = NEW.tenant_id
    ) THEN
        RAISE EXCEPTION 'role % is not a role of this site', NEW.role_id
            USING ERRCODE = 'check_violation';
    END IF;
    RETURN NEW;
END;
$function$;

CREATE OR REPLACE FUNCTION user_roles_no_site_role()
 RETURNS trigger
 LANGUAGE plpgsql
AS $function$
BEGIN
    IF EXISTS (SELECT 1 FROM roles WHERE id = NEW.role_id AND tenant_id IS NOT NULL) THEN
        RAISE EXCEPTION 'role % is a site role and is assigned on its site only', NEW.role_id
            USING ERRCODE = 'check_violation';
    END IF;
    RETURN NEW;
END;
$function$;

CREATE OR REPLACE FUNCTION user_roles_network_account()
 RETURNS trigger
 LANGUAGE plpgsql
AS $function$
BEGIN
    IF NOT EXISTS (
        SELECT 1 FROM users
        WHERE id = NEW.user_id AND tenant_id = '0193a5a0-0001-7000-8000-000000000001'
    ) THEN
        RAISE EXCEPTION 'account % belongs to a site and holds no network role', NEW.user_id
            USING ERRCODE = 'check_violation';
    END IF;
    RETURN NEW;
END;
$function$;

CREATE OR REPLACE FUNCTION users_site_membership()
 RETURNS trigger
 LANGUAGE plpgsql
AS $function$
BEGIN
    IF NEW.tenant_id <> '0193a5a0-0001-7000-8000-000000000001'::uuid THEN
        INSERT INTO user_tenant (user_id, tenant_id, is_active)
        VALUES (NEW.id, NEW.tenant_id, TRUE)
        ON CONFLICT DO NOTHING;
    END IF;
    RETURN NEW;
END;
$function$;

CREATE OR REPLACE FUNCTION site_implicit_role_may_hold(permission text)
 RETURNS boolean
 LANGUAGE sql
 IMMUTABLE
AS $function$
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
$function$;

CREATE OR REPLACE FUNCTION seed_site_implicit_roles(site uuid)
 RETURNS void
 LANGUAGE plpgsql
AS $function$
DECLARE
    implicit RECORD;
    site_role UUID;
BEGIN
    IF site = '0193a5a0-0001-7000-8000-000000000001' THEN
        RETURN;
    END IF;
    FOR implicit IN
        SELECT * FROM (VALUES
            ('anonymous user', '00000000-0000-0000-0000-000000000001'::uuid),
            ('authenticated user', '00000000-0000-0000-0000-000000000002'::uuid)
        ) AS v (local_name, network_role)
    LOOP
        INSERT INTO roles (id, name, tenant_id, local_name)
        VALUES (gen_random_uuid(), implicit.local_name || '@' || site::text, site,
                implicit.local_name)
        ON CONFLICT (name) DO NOTHING;
        SELECT id INTO site_role FROM roles
        WHERE tenant_id = site AND local_name = implicit.local_name;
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
$function$;

CREATE OR REPLACE FUNCTION tenant_seed_implicit_roles()
 RETURNS trigger
 LANGUAGE plpgsql
AS $function$
BEGIN
    PERFORM seed_site_implicit_roles(NEW.id);
    RETURN NULL;
END;
$function$;

-- Permission names that named a site a blog. A role may hold both names (a
-- grant of the new name was accepted as an unknown permission before), so
-- each grant is copied to the new name, keeping one where both exist, and
-- then the old name is removed.
CREATE TEMPORARY TABLE site_permission_rename (
    old_name VARCHAR(255) PRIMARY KEY,
    new_name VARCHAR(255) NOT NULL
) ON COMMIT DROP;
INSERT INTO site_permission_rename (old_name, new_name) VALUES
    ('administer blog gathers', 'administer site gathers'),
    ('administer blog item types', 'administer site item types'),
    ('administer blog members', 'administer site members'),
    ('administer blog plugins', 'administer site plugins'),
    ('administer blog text formats', 'administer site text formats'),
    ('view own blog mail', 'view own site mail');
INSERT INTO role_permissions (role_id, permission)
SELECT rp.role_id, r.new_name
FROM role_permissions rp
JOIN site_permission_rename r ON r.old_name = rp.permission
ON CONFLICT DO NOTHING;
DELETE FROM role_permissions rp
USING site_permission_rename r
WHERE rp.permission = r.old_name;
