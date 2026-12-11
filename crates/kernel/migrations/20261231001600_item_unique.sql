-- BG11 part 4a: unique fields.
--
-- `item_unique` holds one claim per value of a unique field: the blog, the
-- item type, the field and the value's key (`content::unique::UniqueField::value_key`:
-- `v:` and the normalized value, or `h:` and its SHA-256 hex when it is longer
-- than 256 bytes). The primary key is what makes a field unique: a second
-- item of the type on the blog cannot claim a key another holds, whatever
-- writes it, and two concurrent writes of one key meet here.
--
-- Claims are written in each item write's own transaction by
-- `content::item_write::apply_row_effects`, so no claim exists without its
-- item; an item's claims go with it. `stage_id` is the stage the claim was
-- made in (NULL for Live); it is not part of the key.
--
-- A new table: compatible with the previous release, which never reads it.
CREATE TABLE IF NOT EXISTS item_unique (
    tenant_id  UUID        NOT NULL,
    item_type  VARCHAR(32) NOT NULL,
    field      VARCHAR(64) NOT NULL,
    value_key  TEXT        NOT NULL,
    item_id    UUID        NOT NULL REFERENCES item(id) ON DELETE CASCADE,
    stage_id   UUID,
    PRIMARY KEY (tenant_id, item_type, field, value_key)
);

CREATE INDEX IF NOT EXISTS item_unique_item ON item_unique (item_id);

-- Whatever writes a type's field definitions (the admin, a plugin's
-- declaration, a config import, plain SQL), two rules hold, here where every
-- writer passes:
--
-- * `unique` is turned on only for a field that holds no value yet, on any
--   item of the type or any stage's pending revision of one. The backfill
--   that claims existing values comes later (BG11p4b); until then such a
--   definition is refused.
-- * A field whose `unique` is turned off, or that is removed, loses its
--   claims.
--
-- A blog's own copy of a type (`blog_item_type`) judges that blog's items
-- and claims only.
CREATE OR REPLACE FUNCTION item_unique_definition_guard() RETURNS trigger
LANGUAGE plpgsql AS $$
DECLARE
    blog UUID;
    old_settings JSONB;
    old_type TEXT;
    new_unique TEXT[];
    old_unique TEXT[] := ARRAY[]::TEXT[];
    turned_on TEXT;
BEGIN
    IF TG_TABLE_NAME = 'blog_item_type' THEN
        blog := NEW.tenant_id;
    END IF;
    -- What the row held. An upsert (`INSERT ... ON CONFLICT DO UPDATE`, as a
    -- config import and a plugin's declaration write a type) fires this for
    -- the insert first, with no OLD: the stored row is the one it replaces.
    IF TG_OP = 'UPDATE' THEN
        old_settings := OLD.settings;
        old_type := OLD.type;
    ELSIF blog IS NULL THEN
        SELECT t.settings, t.type INTO old_settings, old_type
        FROM item_type t WHERE t.type = NEW.type;
    ELSE
        SELECT t.settings, t.type INTO old_settings, old_type
        FROM blog_item_type t WHERE t.tenant_id = blog AND t.type = NEW.type;
    END IF;
    SELECT COALESCE(array_agg(f ->> 'field_name'), ARRAY[]::TEXT[]) INTO new_unique
    FROM jsonb_array_elements(
        CASE WHEN jsonb_typeof(NEW.settings -> 'fields') = 'array'
             THEN NEW.settings -> 'fields' ELSE '[]'::jsonb END) AS f
    WHERE COALESCE(f -> 'settings' -> 'constraints' -> 'unique', 'false'::jsonb)
          NOT IN ('false'::jsonb, 'null'::jsonb);
    SELECT COALESCE(array_agg(f ->> 'field_name'), ARRAY[]::TEXT[]) INTO old_unique
    FROM jsonb_array_elements(
        CASE WHEN jsonb_typeof(old_settings -> 'fields') = 'array'
             THEN old_settings -> 'fields' ELSE '[]'::jsonb END) AS f
    WHERE COALESCE(f -> 'settings' -> 'constraints' -> 'unique', 'false'::jsonb)
          NOT IN ('false'::jsonb, 'null'::jsonb);

    FOREACH turned_on IN ARRAY new_unique LOOP
        CONTINUE WHEN turned_on = ANY(old_unique) AND old_type = NEW.type;
        IF EXISTS (
            SELECT 1 FROM item i
            WHERE i.type = NEW.type AND (blog IS NULL OR i.tenant_id = blog)
              AND COALESCE(i.fields -> turned_on, 'null'::jsonb)
                  NOT IN ('null'::jsonb, '""'::jsonb, '[]'::jsonb)
        ) OR EXISTS (
            SELECT 1 FROM stage_item_revision p
            JOIN item i ON i.id = p.item_id
            JOIN item_revision r ON r.id = p.revision_id
            WHERE i.type = NEW.type AND (blog IS NULL OR i.tenant_id = blog)
              AND COALESCE(r.fields -> turned_on, 'null'::jsonb)
                  NOT IN ('null'::jsonb, '""'::jsonb, '[]'::jsonb)
        ) THEN
            RAISE EXCEPTION
                'field ''%'' of type ''%'' already holds values: unique can be turned on only for a field with none until the backfill that checks existing values comes (BG11p4b)',
                turned_on, NEW.type
                USING ERRCODE = 'check_violation';
        END IF;
    END LOOP;

    -- On the insert half of an upsert the update half follows and does this
    -- with the same rows; a plain insert of a new type has nothing to delete.
    IF TG_OP = 'UPDATE' THEN
        DELETE FROM item_unique u
        WHERE u.item_type = OLD.type
          AND (blog IS NULL OR u.tenant_id = blog)
          AND u.field = ANY(old_unique)
          AND NOT (u.field = ANY(new_unique) AND OLD.type = NEW.type);
    END IF;
    RETURN NEW;
END;
$$;

CREATE TRIGGER item_type_unique_guard
    BEFORE INSERT OR UPDATE OF settings, type ON item_type
    FOR EACH ROW EXECUTE FUNCTION item_unique_definition_guard();

CREATE TRIGGER blog_item_type_unique_guard
    BEFORE INSERT OR UPDATE OF settings, type ON blog_item_type
    FOR EACH ROW EXECUTE FUNCTION item_unique_definition_guard();
