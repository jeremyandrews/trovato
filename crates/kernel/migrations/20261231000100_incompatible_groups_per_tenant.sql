-- Hosted tenancy part 7: groups per blog.
--
-- A group type is the network's (`tenant_id` NULL, every row stored before
-- this) or one blog's own. A blog sees the network's types and its own, never
-- another blog's; two blogs may each own a type of the same machine name. A
-- blog type never shadows a network type: the trigger below refuses either
-- name clash, under a lock per name so two writers cannot both pass. Deleting
-- a blog deletes its own types.
--
-- A relationship belongs to its group's blog. Every row already stored takes
-- its group item's `tenant_id`, so each existing membership and grouped item
-- stays on the blog its group is on; a single site's rows all stay on the
-- default tenant.
--
-- trovato:contract 0.106.0: the key `group_type (machine_name)` is no longer named by this tree, whose group type save names `(machine_name) WHERE tenant_id IS NULL` or `(tenant_id, machine_name) WHERE tenant_id IS NOT NULL`; the previous release's group type save still names the old key as its `ON CONFLICT` arbiter and would fail, so this file is `_incompatible_`
ALTER TABLE group_type
    ADD COLUMN IF NOT EXISTS tenant_id UUID NULL
    REFERENCES tenant(id) ON DELETE CASCADE;
ALTER TABLE group_type DROP CONSTRAINT group_type_pkey;
-- The network's names are unique among themselves, each blog's among its own.
CREATE UNIQUE INDEX group_type_network_name_uq
    ON group_type (machine_name) WHERE tenant_id IS NULL;
CREATE UNIQUE INDEX group_type_blog_name_uq
    ON group_type (tenant_id, machine_name) WHERE tenant_id IS NOT NULL;

-- A blog type may not take a network type's name, nor a network type a name
-- some blog already owns: either would leave that blog with two types of one
-- name.
CREATE FUNCTION group_type_no_shadow() RETURNS trigger AS $$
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
        RAISE EXCEPTION 'group type % is owned by a blog', NEW.machine_name
            USING ERRCODE = 'unique_violation';
    END IF;
    RETURN NEW;
END;
$$ LANGUAGE plpgsql;

CREATE TRIGGER group_type_no_shadow
    BEFORE INSERT OR UPDATE OF machine_name, tenant_id ON group_type
    FOR EACH ROW EXECUTE FUNCTION group_type_no_shadow();

ALTER TABLE group_relationship
    ADD COLUMN IF NOT EXISTS tenant_id UUID NOT NULL
    DEFAULT '0193a5a0-0001-7000-8000-000000000001'
    REFERENCES tenant(id) ON DELETE CASCADE;
UPDATE group_relationship gr
SET tenant_id = g.tenant_id
FROM item g
WHERE g.id = gr.group_id AND gr.tenant_id <> g.tenant_id;

-- A user's memberships on one blog: the grants' standing query and the
-- "my groups" list.
CREATE INDEX idx_group_relationship_tenant_member
    ON group_relationship (tenant_id, target_id, group_id) WHERE kind = 'member';
