-- The names a comment type has used for links (BG11 part 10).
--
-- A comment keeps what it holds under a name when the field goes, and a link to an
-- item is shown only to those who may open the item: under a field of another kind
-- nothing would decide that. So a name a comment type has ever used for a `Link` is
-- never a field of another kind on that type, whatever is stored. The database
-- remembers and refuses, so that no way to write a type is left out.

-- `tenant_id` is NULL for a name of a type every site reads. A template is read by
-- the main site alone, and its names are that site's.
CREATE TABLE comment_link_name (
    tenant_id UUID REFERENCES tenant(id) ON DELETE CASCADE,
    type VARCHAR(32) NOT NULL,
    field TEXT NOT NULL,
    UNIQUE NULLS NOT DISTINCT (tenant_id, type, field)
);

-- The fields of a type's settings, and whether each is a `Link`, which is also
-- written `{"Link": null}`.
CREATE FUNCTION comment_type_fields(settings JSONB) RETURNS TABLE (name TEXT, is_link BOOLEAN)
LANGUAGE sql IMMUTABLE AS $$
    SELECT f ->> 'field_name', f -> 'field_type' ? 'Link'
    FROM jsonb_path_query(settings, 'lax $.fields[*]') f
$$;

CREATE FUNCTION comment_link_names() RETURNS trigger
LANGUAGE plpgsql SET search_path FROM CURRENT AS $$
DECLARE
    main CONSTANT UUID := '0193a5a0-0001-7000-8000-000000000001';
    written JSONB := to_jsonb(CASE WHEN TG_OP = 'DELETE' THEN OLD ELSE NEW END);
    type_name TEXT := written ->> 'type';
    site UUID := CASE WHEN written ->> 'template' = 'true' THEN main
                      ELSE (written ->> 'tenant_id')::uuid END;
    shared JSONB;
    had JSONB;
    has JSONB;
    taken TEXT;
BEGIN
    -- What the site reads without a type of its own.
    IF TG_TABLE_NAME = 'site_item_type' AND TG_OP <> 'UPDATE' THEN
        SELECT t.settings INTO shared FROM item_type t
        WHERE t.type = type_name AND t.kind = 'comment' AND (NOT t.template OR site = main)
        FOR SHARE;
    END IF;
    IF TG_OP = 'DELETE' THEN
        -- Whoever reads no type of the name any more has no names left.
        DELETE FROM comment_link_name n WHERE n.type = type_name
            AND NOT EXISTS (SELECT 1 FROM item_type t WHERE t.type = type_name
                AND (NOT t.template OR n.tenant_id IS NULL OR n.tenant_id = main))
            AND NOT EXISTS (SELECT 1 FROM site_item_type s WHERE s.type = type_name
                AND (n.tenant_id IS NULL OR n.tenant_id = s.tenant_id));
        had := OLD.settings;
        has := shared;
    ELSIF NEW.kind = 'comment' THEN
        had := CASE WHEN TG_OP = 'UPDATE' THEN OLD.settings ELSE shared END;
        has := NEW.settings;
        INSERT INTO comment_link_name (tenant_id, type, field)
        SELECT site, type_name, f.name FROM comment_type_fields(has) f
        WHERE f.is_link AND length(f.name) <= 255
        ON CONFLICT DO NOTHING;
    END IF;
    -- A site is held to its own names and those of a type every site reads, and such
    -- a type to everybody's. A field that was no link before stays as it is.
    SELECT n.field INTO taken
    FROM comment_type_fields(has) f
    JOIN comment_link_name n ON n.type = type_name AND n.field = f.name
         AND (site IS NULL OR n.tenant_id IS NULL OR n.tenant_id = site)
    WHERE NOT f.is_link AND NOT EXISTS (
        SELECT 1 FROM comment_type_fields(had) o WHERE o.name = f.name AND NOT o.is_link)
    LIMIT 1;
    IF FOUND THEN
        RAISE EXCEPTION 'The name % was used for links on this comment type. Choose another name for the new field.', taken
            USING ERRCODE = 'check_violation', CONSTRAINT = 'comment_link_names';
    END IF;
    RETURN NULL;
END;
$$;

-- Until now a plugin or a tool could leave any value in a comment, so the names under
-- which a comment, or a past version of one, holds a link to an item are remembered
-- too. This reads the fields of every comment and of its past versions once, and locks
-- none. A comment's own three fields hold no links. A name of more than 255 characters,
-- here and in the trigger, is left out: the index could not hold any length.
INSERT INTO comment_link_name (tenant_id, type, field)
SELECT DISTINCT c.tenant_id, c.type, k.key
FROM (SELECT tenant_id, type, fields FROM item WHERE kind = 1
      UNION ALL
      SELECT i.tenant_id, i.type, r.fields
      FROM item_revision r JOIN item i ON i.id = r.item_id WHERE i.kind = 1) c
CROSS JOIN LATERAL jsonb_each(
    CASE WHEN jsonb_typeof(c.fields) = 'object' THEN c.fields END) k
WHERE k.key NOT IN ('body', 'parent', 'tombstone')
  AND length(k.key) <= 255
  AND jsonb_path_exists(k.value, 'lax $.target_item ? (@ != null)');

-- After the write, so that an upsert is judged by what it changed.
CREATE TRIGGER comment_link_names AFTER INSERT OR UPDATE OR DELETE ON item_type
    FOR EACH ROW EXECUTE FUNCTION comment_link_names();
CREATE TRIGGER comment_link_names AFTER INSERT OR UPDATE OR DELETE ON site_item_type
    FOR EACH ROW EXECUTE FUNCTION comment_link_names();

-- Remember the links there are now. A write that changes no field is never refused.
UPDATE item_type SET label = label WHERE kind = 'comment';
UPDATE site_item_type SET label = label WHERE kind = 'comment';
