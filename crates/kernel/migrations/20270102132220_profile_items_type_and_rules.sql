-- Every account has a profile item, 1 of 3: the type, the rules and what makes
-- them (BG11 part 14).
--
-- A profile is an item of the kind `profile` (code 4, a row of `item_kind` since
-- 20261231003300), written by the kernel with the account and deleted with it.
-- It holds what a person says about themselves and how they want to be told of
-- things. Their name, address, password and state stay on `users`.
--
-- What this file does:
--
--   1. Stops the upgrade when the site has a type that would be in the way,
--      with nothing of this file done.
--   2. Makes the one type of the kind, `profile`, and keeps it the only one.
--   3. `create_profiles`, the one function that writes a profile, and
--      `profiles_for_accounts`, which calls it for the accounts there are. The
--      next two files make the index and run it.
--   4. Triggers that keep an account and its profile together: a profile keeps
--      its author, goes with the account and is on the account's site, whatever
--      statement writes the account.
--
-- Additive in what it stores. The release has planned downtime all the same, for the
-- tags and the item types of each site (UPGRADING.md): a server of the release before
-- this must not run beside it. One that did would take a profile for something its
-- person wrote: it would make a site for an existing account with a copy of the account
-- that has no password, refuse an import that deletes an account, and show everyone who
-- reviews proposals one about a profile. An account it made has no profile until its
-- person opens their profile to edit it.

-- ---------------------------------------------------------------------------
-- 1. What would be in the way
-- ---------------------------------------------------------------------------

DO $$
DECLARE
    taken TEXT;
BEGIN
    SELECT string_agg(format('%s (kind %s)', type, kind), ', ' ORDER BY type) INTO taken
    FROM item_type WHERE type = 'profile' OR kind = 'profile';
    IF taken IS NOT NULL THEN
        RAISE EXCEPTION 'the item type `profile` and the kind of that name are the kernel''s own from this release, and this site has: %. UPGRADING.md, "Every account has a profile item", says how to rename it', taken;
    END IF;
    SELECT string_agg(COALESCE(tenant_id::text, 'the network'), ', ' ORDER BY tenant_id) INTO taken
    FROM group_type WHERE machine_name = 'profile';
    IF taken IS NOT NULL THEN
        RAISE EXCEPTION 'the name `profile` is the kernel''s own from this release, and there is a group type of that name of: %. UPGRADING.md, "Every account has a profile item", says how to rename it', taken;
    END IF;
    SELECT string_agg(tenant_id::text, ', ' ORDER BY tenant_id) INTO taken
    FROM site_item_type WHERE type = 'profile';
    IF taken IS NOT NULL THEN
        RAISE EXCEPTION 'the item type `profile` is the kernel''s own from this release, and these sites have a type of that name: %. UPGRADING.md, "Every account has a profile item", says how to rename it', taken;
    END IF;
END;
$$;

-- ---------------------------------------------------------------------------
-- 2. The type
-- ---------------------------------------------------------------------------

-- A kind whose items no editor makes by `create {type} content` gives the `system`
-- role no such permission. The list had lost some of these kinds; a grant a type
-- of theirs was given meanwhile opens nothing, and is left. Otherwise as
-- 20270102074703_incompatible_item_types_per_site.sql has it, which this replaces.
CREATE OR REPLACE FUNCTION item_type_grant_system_create() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    IF NEW.kind IN ('comment', 'tag', 'profile', 'menu_link', 'translation', 'tile') THEN
        RETURN NULL;
    END IF;
    IF NOT NEW.template THEN
        PERFORM grant_system_create(NEW.type);
        RETURN NULL;
    END IF;
    PERFORM pg_advisory_xact_lock_shared(96, 1);
    INSERT INTO role_permissions (role_id, permission)
    SELECT r.id, 'create ' || NEW.type || ' content'
    FROM roles r
    WHERE r.machine_name = 'system' AND r.tenant_id IS NULL
    FOR KEY SHARE OF r
    ON CONFLICT DO NOTHING;
    RETURN NULL;
END;
$$;

-- The type is in the catalogue, so every site has one, those made later too, and
-- a site that changes its own gets a copy, as of any type the kernel ships.

INSERT INTO item_type (type, label, description, has_title, title_label, plugin, kind, settings)
VALUES ('profile', 'Profile', 'What a person says about themselves, and how they are told of things. Made with each account.',
        FALSE, 'Title', 'core', 'profile', '{
  "has_page": false,
  "fields": [
    {"field_name": "notify_email", "label": "Notify me by email", "field_type": "Boolean",
     "required": false, "cardinality": 1, "settings": {"visibility": "private"}},
    {"field_name": "notify_site", "label": "Notify me on the site", "field_type": "Boolean",
     "required": false, "cardinality": 1, "settings": {"visibility": "private"}},
    {"field_name": "notify_push", "label": "Notify me on my devices", "field_type": "Boolean",
     "required": false, "cardinality": 1, "settings": {"visibility": "private"}},
    {"field_name": "digest_frequency", "label": "How often to send a digest", "field_type": "List",
     "required": false, "cardinality": 1, "settings": {"visibility": "private", "allowed_values": [
       {"key": "immediately", "label": "Immediately"}, {"key": "daily", "label": "Daily"},
       {"key": "weekly", "label": "Weekly"}, {"key": "never", "label": "Never"}]}},
    {"field_name": "quiet_hours_start", "label": "Quiet hours start", "field_type": {"Text": {"max_length": 5}},
     "required": false, "cardinality": 1,
     "settings": {"visibility": "private", "constraints": {"pattern": "([01][0-9]|2[0-3]):[0-5][0-9]"}}},
    {"field_name": "quiet_hours_end", "label": "Quiet hours end", "field_type": {"Text": {"max_length": 5}},
     "required": false, "cardinality": 1,
     "settings": {"visibility": "private", "constraints": {"pattern": "([01][0-9]|2[0-3]):[0-5][0-9]"}}}
  ]
}');

-- `profile` is of the kind `profile`, and nothing else is, in the catalogue and
-- among a site's own: with `type` the key of the one table, and the site and the
-- type of the other, a site has one type of the kind.
CREATE FUNCTION item_type_one_profile() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF (NEW.type = 'profile') IS DISTINCT FROM (NEW.kind = 'profile')
       OR (TG_OP = 'UPDATE' AND OLD.type = 'profile' AND NEW.type <> 'profile') THEN
        RAISE EXCEPTION 'the item type `profile` is the one type of the kind `profile`: `%` cannot be a type of the kind `%`',
            NEW.type, NEW.kind
            USING ERRCODE = 'check_violation', CONSTRAINT = 'item_type_one_profile';
    END IF;
    RETURN NEW;
END;
$$;
CREATE TRIGGER item_type_one_profile
    BEFORE INSERT OR UPDATE OF type, kind ON item_type
    FOR EACH ROW EXECUTE FUNCTION item_type_one_profile();
CREATE TRIGGER item_type_one_profile
    BEFORE INSERT ON site_item_type
    FOR EACH ROW EXECUTE FUNCTION item_type_one_profile();

-- ---------------------------------------------------------------------------
-- 3. What makes a profile
-- ---------------------------------------------------------------------------

-- The profile of each of `p_accounts` that has none, with its first version:
-- on the account's site, on Live, in the site's default language, holding the
-- defaults of the notification fields and nothing of the account. A service
-- account and the anonymous one are nobody's and get none. Returns how many it
-- made.
--
-- Every path that writes an account calls this in the same transaction, most of
-- them in the `RETURNING` of the statement that writes it, which sees the row.
-- Asked twice, also by two sessions at once, it makes one: the second waits for
-- the first at `idx_item_profile_author`.
--
-- A profile is as old as its account, to the second and never ahead of it, so
-- the ones an upgrade makes are not the newest items of the site.
--
-- The accounts are held until the caller commits, as a reference to them holds
-- them, by a statement of its own, so what is read after it is what is so: a
-- deletion of the account waits and takes the profile along, and so does a move
-- to another site (`users_site_change_waits`); after either this makes none, or
-- one on the new site. A sign in is not kept waiting. The site is held first, as
-- its deletion takes it before the accounts.
CREATE FUNCTION create_profiles(p_accounts UUID[]) RETURNS BIGINT
LANGUAGE plpgsql AS $$
DECLARE
    made BIGINT;
BEGIN
    PERFORM 1 FROM tenant t
    WHERE t.id IN (SELECT u.tenant_id FROM users u WHERE u.id = ANY (p_accounts))
    ORDER BY t.id FOR KEY SHARE OF t;
    PERFORM 1 FROM users u WHERE u.id = ANY (p_accounts) ORDER BY u.id FOR KEY SHARE;
    WITH wanted AS (
        SELECT u.id AS account, u.tenant_id, translation_new_id() AS item,
               translation_new_id() AS revision,
               floor(extract(epoch FROM LEAST(u.created, clock_timestamp())))::bigint AS at
        FROM users u
        WHERE u.id = ANY (p_accounts) AND u.service_kind IS NULL
          AND u.id <> '00000000-0000-0000-0000-000000000000'
          AND NOT EXISTS (SELECT 1 FROM item i WHERE i.author_id = u.id AND i.kind = 4)
    ), profile AS (
        INSERT INTO item (id, current_revision_id, type, title, author_id, status, created,
                          changed, fields, language, item_group_id, tenant_id)
        SELECT w.item, w.revision, 'profile', 'Profile', w.account, 1, w.at, w.at,
               '{"notify_email": true, "notify_site": true, "notify_push": false}',
               COALESCE((SELECT id FROM language WHERE is_default LIMIT 1), 'en'),
               w.item, w.tenant_id
        FROM wanted w
        ON CONFLICT (author_id) WHERE kind = 4 DO NOTHING
        RETURNING id, current_revision_id, title, author_id, status, created, fields, tenant_id
    )
    INSERT INTO item_revision (id, item_id, author_id, title, status, fields, created, tenant_id)
    SELECT p.current_revision_id, p.id, p.author_id, p.title, p.status, p.fields, p.created,
           p.tenant_id
    FROM profile p;
    GET DIAGNOSTICS made = ROW_COUNT;
    RETURN made;
END;
$$;

-- `create_profiles` for every account of every site, `batch` accounts at a
-- time, each batch committed on its own. A run that was stopped is run again:
-- what it wrote stays, and it walks past it.
--
-- It never waits for an account while it holds another, so nothing that takes
-- accounts in an order of its own can deadlock with it: a batch passes by those
-- somebody holds, and each of them is waited for alone, after the batch is
-- committed.
--
-- It stays after the upgrade. A server of the previous release that was still
-- running can make accounts without a profile, and
-- `CALL profiles_for_accounts(10000);` finds them (UPGRADING.md).
CREATE PROCEDURE profiles_for_accounts(batch INT) LANGUAGE plpgsql AS $$
DECLARE
    after UUID := '00000000-0000-0000-0000-000000000000';
    last UUID;
    accounts UUID[];
    one UUID;
BEGIN
    LOOP
        SELECT b.id INTO last FROM (
            SELECT u.id FROM users u
            WHERE u.id > after AND u.service_kind IS NULL
              AND NOT EXISTS (SELECT 1 FROM item i WHERE i.author_id = u.id AND i.kind = 4)
            ORDER BY u.id LIMIT batch
        ) b ORDER BY b.id DESC LIMIT 1;
        EXIT WHEN last IS NULL;
        -- As `create_profiles` holds them, which then waits for none.
        SELECT array_agg(l.id) INTO accounts FROM (
            SELECT u.id FROM users u JOIN tenant t ON t.id = u.tenant_id
            WHERE u.id > after AND u.id <= last AND u.service_kind IS NULL
              AND NOT EXISTS (SELECT 1 FROM item i WHERE i.author_id = u.id AND i.kind = 4)
            ORDER BY u.id FOR KEY SHARE OF u, t SKIP LOCKED
        ) l;
        IF accounts IS NOT NULL THEN
            PERFORM create_profiles(accounts);
        END IF;
        COMMIT;
        -- Those somebody held.
        SELECT array_agg(u.id ORDER BY u.id) INTO accounts FROM users u
        WHERE u.id > after AND u.id <= last AND u.service_kind IS NULL
          AND NOT EXISTS (SELECT 1 FROM item i WHERE i.author_id = u.id AND i.kind = 4);
        FOREACH one IN ARRAY COALESCE(accounts, '{}') LOOP
            PERFORM create_profiles(ARRAY[one]);
            COMMIT;
        END LOOP;
        after := last;
    END LOOP;
END;
$$;

-- A profile is no page a menu link leads to: a link written `/item/{its id}` is a path
-- like any other. Otherwise as 20270102120505_incompatible_menu_links_into_items.sql
-- has it, which this replaces.
CREATE OR REPLACE FUNCTION menu_link_target(site UUID, path TEXT) RETURNS UUID
LANGUAGE sql STABLE AS $$
    SELECT i.id FROM item i
    WHERE i.tenant_id = site AND i.kind IN (SELECT k.code FROM item_kind k
                                          WHERE k.name NOT IN ('comment', 'menu_link', 'profile', 'translation'))
      AND i.id = (
        SELECT CASE WHEN s.source ~ '^/item/[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$'
                    THEN substr(s.source, 7)::uuid END
        FROM (SELECT CASE WHEN path LIKE '/item/%' THEN path
                          WHEN path ~ '[?#]' THEN NULL
                          ELSE (SELECT a.source FROM url_alias a
                                WHERE a.tenant_id = site AND a.alias = path
                                  AND a.stage_id = '0193a5a0-0000-7000-8000-000000000001'
                                ORDER BY (a.language = (SELECT id FROM language WHERE is_default)) DESC,
                                         a.created DESC, a.id DESC
                                LIMIT 1) END AS source) s)
$$;

-- ---------------------------------------------------------------------------
-- 4. An account and its profile
-- ---------------------------------------------------------------------------

-- A profile's author never changes. What hands every item of an account that is
-- being deleted to the `deleted user` account, or to the anonymous one, as the
-- release before this does, passes the profile by: it goes with the account.
CREATE FUNCTION item_profile_keeps_its_author() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF NEW.author_id = '00000000-0000-0000-0000-000000000000'
       OR EXISTS (SELECT 1 FROM users WHERE id = NEW.author_id AND service_kind IS NOT NULL) THEN
        RETURN NULL;
    END IF;
    RAISE EXCEPTION 'item % is the profile of account %, and cannot become another account''s',
        OLD.id, OLD.author_id
        USING ERRCODE = 'check_violation', CONSTRAINT = 'item_profile_keeps_its_author';
END;
$$;
CREATE TRIGGER item_profile_keeps_its_author
    BEFORE UPDATE OF author_id ON item
    FOR EACH ROW WHEN (OLD.kind = 4 AND OLD.author_id IS DISTINCT FROM NEW.author_id)
    EXECUTE FUNCTION item_profile_keeps_its_author();

-- Whatever deletes an account deletes its profile, with its versions,
-- translations and references, which cascade. The row is locked before this
-- runs, so a profile that is being made meanwhile is there to be found.
CREATE FUNCTION users_profile_deleted() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    DELETE FROM item WHERE author_id = OLD.id AND kind = 4;
    RETURN OLD;
END;
$$;
CREATE TRIGGER users_profile_deleted
    BEFORE DELETE ON users
    FOR EACH ROW EXECUTE FUNCTION users_profile_deleted();

-- A deleted site's accounts go with it by a cascade, which comes after the check
-- that no item is left on the site: their profiles go before.
CREATE FUNCTION tenant_profiles_deleted() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    DELETE FROM item WHERE tenant_id = OLD.id AND kind = 4;
    RETURN OLD;
END;
$$;
CREATE TRIGGER tenant_profiles_deleted
    BEFORE DELETE ON tenant
    FOR EACH ROW EXECUTE FUNCTION tenant_profiles_deleted();

-- An account that moves to another site waits for whoever is making its profile
-- (`create_profiles` holds the account as a reference does, which an update of
-- `tenant_id` alone does not wait for), so the profile is there to follow it. The
-- kernel holds the account whole before it moves it (`adopt_account`), as every
-- statement that moves one should: this is for the ones that do not, the release
-- before's among them, and by then the update holds a part of the account.
CREATE FUNCTION users_site_change_waits() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    PERFORM 1 FROM users WHERE id = NEW.id FOR UPDATE;
    RETURN NEW;
END;
$$;
CREATE TRIGGER users_site_change_waits
    BEFORE UPDATE OF tenant_id ON users
    FOR EACH ROW WHEN (OLD.tenant_id IS DISTINCT FROM NEW.tenant_id)
    EXECUTE FUNCTION users_site_change_waits();

-- An account a new site takes over (it owns nothing else) takes its profile
-- along, with the same id and what it holds. A version is never changed, its
-- site included, so the profile starts there with one version: its history and
-- its translations stay behind with the site it left.
CREATE FUNCTION users_profile_follows() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE
    kept item%ROWTYPE;
    words JSONB;
BEGIN
    DELETE FROM item WHERE author_id = NEW.id AND kind = 4 RETURNING * INTO kept;
    IF NOT FOUND THEN
        RETURN NULL;
    END IF;
    words := kept.fields;
    kept.tenant_id := NEW.tenant_id;
    kept.current_revision_id := translation_new_id();
    WITH profile AS (
        INSERT INTO item SELECT kept.* RETURNING *
    )
    INSERT INTO item_revision (id, item_id, author_id, title, status, fields, created, tenant_id)
    SELECT p.current_revision_id, p.id, p.author_id, p.title, p.status, words, p.changed, p.tenant_id
    FROM profile p;
    RETURN NULL;
END;
$$;
CREATE TRIGGER users_profile_follows
    AFTER UPDATE OF tenant_id ON users
    FOR EACH ROW WHEN (OLD.tenant_id IS DISTINCT FROM NEW.tenant_id)
    EXECUTE FUNCTION users_profile_follows();
