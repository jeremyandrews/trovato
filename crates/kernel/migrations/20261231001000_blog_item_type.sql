-- Hosted tenancy part 9: a blog's own item types.
--
-- `item_type` is the network's definitions, what every row stored before this
-- is, and stays exactly as it was: the previous release reads and writes it
-- and names `(type)` as its `ON CONFLICT` arbiter. A blog's own type is a row
-- of `blog_item_type` instead, keyed `(tenant_id, type)`, so two blogs may each
-- own a type of one machine name with different fields. Deleting a blog
-- deletes its types. The previous release never reads this table, so it never
-- sees a blog's type; an item of a blog type is invisible to it as a type,
-- not unreadable.
-- trovato:contract 0.106.0: `item_type_fkey` is replaced by the triggers below, which hold the same rule; no write of the previous release depends on the constraint, only on the rule
CREATE TABLE blog_item_type (
    tenant_id UUID NOT NULL REFERENCES tenant(id) ON DELETE CASCADE,
    type VARCHAR(32) NOT NULL,
    label VARCHAR(255) NOT NULL,
    description TEXT,
    has_title BOOLEAN NOT NULL DEFAULT true,
    title_label VARCHAR(255) DEFAULT 'Title',
    plugin VARCHAR(64) NOT NULL DEFAULT 'core',
    settings JSONB DEFAULT '{}'::jsonb,
    PRIMARY KEY (tenant_id, type)
);

-- A blog's type never shadows a network name, and a network type never takes
-- a name a blog already owns, whatever writes the row. A lock per name makes
-- the two checks safe against each other.
CREATE FUNCTION blog_item_type_no_shadow() RETURNS trigger AS $$
BEGIN
    PERFORM pg_advisory_xact_lock(hashtext('item_type:' || NEW.type));
    IF TG_TABLE_NAME = 'blog_item_type' THEN
        IF EXISTS (SELECT 1 FROM item_type WHERE type = NEW.type) THEN
            RAISE EXCEPTION 'item type % is a network type', NEW.type
                USING ERRCODE = 'unique_violation';
        END IF;
    ELSE
        IF EXISTS (SELECT 1 FROM blog_item_type WHERE type = NEW.type) THEN
            RAISE EXCEPTION 'item type % is a blog''s own type', NEW.type
                USING ERRCODE = 'unique_violation';
        END IF;
    END IF;
    RETURN NEW;
END;
$$ LANGUAGE plpgsql;

CREATE TRIGGER blog_item_type_no_shadow
    BEFORE INSERT OR UPDATE OF type ON blog_item_type
    FOR EACH ROW EXECUTE FUNCTION blog_item_type_no_shadow();
CREATE TRIGGER item_type_no_shadow
    BEFORE INSERT OR UPDATE OF type ON item_type
    FOR EACH ROW EXECUTE FUNCTION blog_item_type_no_shadow();

-- `item.type` named `item_type(type)` as a foreign key, which a blog's own
-- type cannot satisfy. The same rule now holds as triggers: an item's type is
-- a network type or one of its own blog's, and a type that items use is neither
-- deleted nor renamed. The checks on the type table run AFTER the change, so
-- that they see an item a concurrent transaction has just committed.
ALTER TABLE item DROP CONSTRAINT IF EXISTS item_type_fkey;

CREATE FUNCTION item_type_known() RETURNS trigger AS $$
BEGIN
    -- FOR KEY SHARE, as the foreign key took it: a concurrent delete of the
    -- type waits for this transaction, and its own check then sees this item.
    PERFORM 1 FROM item_type WHERE type = NEW.type FOR KEY SHARE;
    IF NOT FOUND THEN
        PERFORM 1 FROM blog_item_type
            WHERE type = NEW.type AND tenant_id = NEW.tenant_id FOR KEY SHARE;
    END IF;
    IF NOT FOUND THEN
        RAISE EXCEPTION 'item type % is not a type of this blog', NEW.type
            USING ERRCODE = 'foreign_key_violation';
    END IF;
    RETURN NEW;
END;
$$ LANGUAGE plpgsql;

CREATE TRIGGER item_type_known
    BEFORE INSERT OR UPDATE OF type, tenant_id ON item
    FOR EACH ROW EXECUTE FUNCTION item_type_known();

CREATE FUNCTION item_type_unused() RETURNS trigger AS $$
BEGIN
    IF TG_OP = 'UPDATE' AND NEW.type IS NOT DISTINCT FROM OLD.type THEN
        RETURN NULL;
    END IF;
    IF TG_TABLE_NAME = 'blog_item_type' THEN
        -- A blog deleted with its types takes its items in the same statement.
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
$$ LANGUAGE plpgsql;

CREATE TRIGGER blog_item_type_unused
    AFTER DELETE OR UPDATE OF type ON blog_item_type
    FOR EACH ROW EXECUTE FUNCTION item_type_unused();
CREATE TRIGGER item_type_unused
    AFTER DELETE OR UPDATE OF type ON item_type
    FOR EACH ROW EXECUTE FUNCTION item_type_unused();

-- The blog permissions that administer a blog's own definitions, held by every
-- blog's owner role (part 8 seeds new blogs the same way).
INSERT INTO role_permissions (role_id, permission)
SELECT r.id, p.permission
FROM roles r
CROSS JOIN (VALUES
    ('administer blog item types'),
    ('administer blog gathers'),
    ('administer blog text formats')
) AS p(permission)
WHERE r.tenant_id IS NOT NULL AND r.local_name = 'owner'
ON CONFLICT DO NOTHING;
