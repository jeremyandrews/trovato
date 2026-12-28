-- Translations as items (BG167): the kind, its type, and what keeps a
-- translation beside its original.
--
-- The words of an item in one language are an item of kind `translation` (code
-- 8, not searchable), whose host is the item they are of:
--
--   `host_id`: the original, as a comment's host is the item it is on. The
--     foreign key deletes a translation with its original.
--   `item_revision.source_revision_id`: the version of the original the words
--     were made from. NULL: not recorded. No foreign key: a revision is
--     immutable, so deleting the source could not clear it.
--
-- Nothing makes such an item yet: translations are still rows of
-- `item_translation`.
--
-- Compatible: a new row, a nullable column with no default, a type no release
-- has items of, and rules no row of an older kernel breaks.
-- trovato:contract 0.107.0: `item_host_by_kind` refuses a comment without a host and a host on anything but a comment or a translation; 0.107.0 keeps comments in a table of their own and writes neither `kind` nor `host_id`

-- A type that has the name already is somebody's own, and is never converted.
DO $$
DECLARE
    taken TEXT;
    stray RECORD;
BEGIN
    SELECT found.what INTO taken FROM (
        SELECT format('the item type "translation" ("%s", of kind %s)', label, kind) AS what
        FROM item_type WHERE type = 'translation' AND kind <> 'translation'
        UNION ALL
        SELECT format('the item type "translation" ("%s") of the site "%s"', s.label, t.machine_name)
        FROM site_item_type s JOIN tenant t ON t.id = s.tenant_id
        WHERE s.type = 'translation'
    ) AS found LIMIT 1;
    IF taken IS NOT NULL THEN
        RAISE EXCEPTION 'This upgrade adds an item type named "translation" for translations, and % has that name. Rename that type with the statements in UPGRADING.md, under "Translations get an item type named `translation`", then run the migrations again. No content is lost.', taken
            USING ERRCODE = 'unique_violation';
    END IF;

    -- Nothing in Trovato writes one; a statement run by hand could have.
    SELECT id, kind INTO stray FROM item
    WHERE (kind IN (1, 8)) <> (host_id IS NOT NULL) LIMIT 1;
    IF FOUND THEN
        RAISE EXCEPTION 'Item % (kind %) breaks a rule this upgrade adds: a comment is on an item (host_id), and no other item is. UPGRADING.md, under "Translations get an item type named `translation`", has the query that lists every such item. Correct or delete them, then run the migrations again.', stray.id, stray.kind
            USING ERRCODE = 'check_violation';
    END IF;
END;
$$;

INSERT INTO item_kind (name, code, searchable) VALUES ('translation', 8, false)
ON CONFLICT (name) DO NOTHING;

ALTER TABLE item_revision ADD COLUMN source_revision_id UUID;

ALTER TABLE item
    ADD CONSTRAINT item_host_by_kind CHECK ((kind IN (1, 8)) = (host_id IS NOT NULL)) NOT VALID;

-- What a translation may be of, and in which language. The original is held
-- until the write commits: its language does not change under a translation on
-- its way in, and a translation that comes after a change sees it.
CREATE FUNCTION item_translation_of() RETURNS TRIGGER AS $$
DECLARE
    original RECORD;
BEGIN
    SELECT kind, language INTO original FROM item WHERE id = NEW.host_id FOR SHARE;
    IF NOT FOUND THEN
        -- The foreign key refuses it.
        RETURN NULL;
    END IF;
    IF original.kind IN (1, 3, 8) THEN
        RAISE EXCEPTION 'item % is of kind %, which is not translated', NEW.host_id, original.kind
            USING ERRCODE = 'check_violation', CONSTRAINT = 'item_translation_of';
    END IF;
    IF original.language = NEW.language THEN
        RAISE EXCEPTION 'item % is written in %, so it has no translation into it',
            NEW.host_id, NEW.language
            USING ERRCODE = 'check_violation', CONSTRAINT = 'item_translation_own_language';
    END IF;
    RETURN NULL;
END;
$$ LANGUAGE plpgsql;

CREATE TRIGGER item_translation_of_insert
    AFTER INSERT ON item
    FOR EACH ROW WHEN (NEW.kind = 8)
    EXECUTE FUNCTION item_translation_of();

CREATE TRIGGER item_translation_of_update
    AFTER UPDATE OF host_id, language ON item
    FOR EACH ROW WHEN (NEW.kind = 8
        AND (OLD.host_id, OLD.language) IS DISTINCT FROM (NEW.host_id, NEW.language))
    EXECUTE FUNCTION item_translation_of();

-- The other side: an original does not take a language it is translated into.
CREATE FUNCTION item_language_is_not_a_translations() RETURNS TRIGGER AS $$
BEGIN
    IF EXISTS (SELECT 1 FROM item
               WHERE host_id = NEW.id AND language = NEW.language AND kind = 8) THEN
        RAISE EXCEPTION 'item % has a translation into %, so it cannot become an item in it',
            NEW.id, NEW.language
            USING ERRCODE = 'check_violation', CONSTRAINT = 'item_translation_own_language';
    END IF;
    RETURN NULL;
END;
$$ LANGUAGE plpgsql;

CREATE TRIGGER item_language_is_not_a_translations
    AFTER UPDATE OF language ON item
    FOR EACH ROW WHEN (OLD.language IS DISTINCT FROM NEW.language)
    EXECUTE FUNCTION item_language_is_not_a_translations();

-- A translation is on its original's stage and site. Checked at commit, from
-- the rows as they then are: a publish moves an item and its translations in
-- one transaction, in no fixed order. The two conditions keep every other write
-- of `item` from queuing a check.
CREATE FUNCTION item_translation_is_beside() RETURNS TRIGGER AS $$
DECLARE
    apart RECORD;
BEGIN
    -- Two statements, so that each reads its rows by an index.
    IF NEW.kind = 8 THEN
        SELECT t.id, t.host_id INTO apart FROM item t JOIN item o ON o.id = t.host_id
        WHERE t.kind = 8 AND t.id = NEW.id
          AND (t.stage_id, t.tenant_id) IS DISTINCT FROM (o.stage_id, o.tenant_id);
    ELSE
        SELECT t.id, t.host_id INTO apart FROM item t JOIN item o ON o.id = t.host_id
        WHERE t.kind = 8 AND t.host_id = NEW.id
          AND (t.stage_id, t.tenant_id) IS DISTINCT FROM (o.stage_id, o.tenant_id)
        LIMIT 1;
    END IF;
    IF FOUND THEN
        RAISE EXCEPTION 'translation % is not on the stage and site of its original, item %',
            apart.id, apart.host_id
            USING ERRCODE = 'check_violation', CONSTRAINT = 'item_translation_is_beside';
    END IF;
    RETURN NULL;
END;
$$ LANGUAGE plpgsql;

CREATE CONSTRAINT TRIGGER item_translation_is_beside_insert
    AFTER INSERT ON item DEFERRABLE INITIALLY DEFERRED
    FOR EACH ROW WHEN (NEW.kind = 8)
    EXECUTE FUNCTION item_translation_is_beside();

CREATE CONSTRAINT TRIGGER item_translation_is_beside_update
    AFTER UPDATE OF host_id, stage_id, tenant_id ON item DEFERRABLE INITIALLY DEFERRED
    FOR EACH ROW WHEN ((OLD.host_id, OLD.stage_id, OLD.tenant_id)
        IS DISTINCT FROM (NEW.host_id, NEW.stage_id, NEW.tenant_id))
    EXECUTE FUNCTION item_translation_is_beside();

-- Making a type gives the `system` role `create <type> content`. No such grant
-- makes a comment, a menu link or a translation, so a type of these kinds gives
-- none.
CREATE OR REPLACE FUNCTION item_type_grant_system_create() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    IF NEW.kind NOT IN ('comment', 'menu_link', 'translation') THEN
        PERFORM grant_system_create(NEW.type);
    END IF;
    RETURN NULL;
END;
$$;

-- The one type of the kind. It has no fields of its own: a translation's fields
-- are its original's type's. `has_page` is off: the words are shown on the
-- original's page.
INSERT INTO item_type (type, label, description, has_title, title_label, plugin, settings, kind)
VALUES ('translation', 'Translation', 'The words of an item in another language.', TRUE,
        'Title', 'core', '{"has_page": false, "fields": []}'::jsonb, 'translation')
ON CONFLICT (type) DO NOTHING;
