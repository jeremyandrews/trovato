-- The names a comment type has used for links (BG11 part 10).
--
-- A comment keeps what it holds under a name when the field goes, and a link to an
-- item is shown only to those who may open the item: under a field of another kind
-- nothing would decide that. So a name a comment type has ever used for a `Link` is
-- never a field of another kind on that type, whatever is stored. The database
-- remembers and refuses, so that no way to write a type is left out.

-- `tenant_id` is NULL for a name of the type every site reads.
CREATE TABLE comment_link_name (
    tenant_id UUID REFERENCES tenant(id) ON DELETE CASCADE,
    type VARCHAR(32) NOT NULL,
    field TEXT NOT NULL,
    UNIQUE NULLS NOT DISTINCT (tenant_id, type, field)
);

CREATE FUNCTION comment_link_names() RETURNS trigger
LANGUAGE plpgsql AS $$
DECLARE
    type_name TEXT;
    site UUID;
    fields JSONB;
    had JSONB;
    taken TEXT;
BEGIN
    IF TG_OP = 'DELETE' THEN
        type_name := OLD.type;
        site := to_jsonb(OLD) ->> 'tenant_id';
        DELETE FROM comment_link_name n WHERE n.type = type_name
            AND NOT EXISTS (SELECT 1 FROM item_type t WHERE t.type = type_name)
            AND NOT EXISTS (SELECT 1 FROM site_item_type s WHERE s.type = type_name);
        -- What the site reads now, unless it is the site that goes.
        SELECT t.settings INTO fields FROM item_type t JOIN tenant s ON s.id = site
        WHERE t.type = type_name AND t.kind = 'comment'
          AND (NOT t.template OR site = '0193a5a0-0001-7000-8000-000000000001')
        FOR SHARE OF t;
    ELSIF NEW.kind = 'comment' THEN
        type_name := NEW.type;
        site := to_jsonb(NEW) ->> 'tenant_id';
        fields := NEW.settings;
        IF TG_OP = 'UPDATE' THEN
            had := OLD.settings;
        END IF;
        INSERT INTO comment_link_name (tenant_id, type, field)
        SELECT site, type_name, f ->> 'field_name'
        FROM jsonb_path_query(fields, 'lax $.fields[*]') f
        WHERE f -> 'field_type' = '"Link"' AND f ->> 'field_name' IS NOT NULL
        ON CONFLICT DO NOTHING;
    END IF;
    -- A site's type is held to its own names and those of the type every site reads,
    -- and that one to everybody's. A field that was no link before stays as it is.
    SELECT n.field INTO taken
    FROM jsonb_path_query(fields, 'lax $.fields[*]') f
    JOIN comment_link_name n ON n.type = type_name AND n.field = f ->> 'field_name'
         AND (site IS NULL OR n.tenant_id IS NULL OR n.tenant_id = site)
    WHERE f -> 'field_type' <> '"Link"' AND NOT EXISTS (
        SELECT 1 FROM jsonb_path_query(had, 'lax $.fields[*]') o
        WHERE o ->> 'field_name' = n.field AND o -> 'field_type' <> '"Link"')
    LIMIT 1;
    IF FOUND THEN
        RAISE EXCEPTION 'The name % was used for links on this comment type. Choose another name for the new field.', taken
            USING ERRCODE = 'check_violation', CONSTRAINT = 'comment_link_names';
    END IF;
    RETURN NULL;
END;
$$;

-- After the write, so that an upsert is judged by what it changed.
CREATE TRIGGER comment_link_names AFTER INSERT OR UPDATE OR DELETE ON item_type
    FOR EACH ROW EXECUTE FUNCTION comment_link_names();
CREATE TRIGGER comment_link_names AFTER INSERT OR UPDATE OR DELETE ON site_item_type
    FOR EACH ROW EXECUTE FUNCTION comment_link_names();

-- Remember what is there now. A write that changes no field is never refused.
UPDATE item_type SET label = label WHERE kind = 'comment';
UPDATE site_item_type SET label = label WHERE kind = 'comment';
