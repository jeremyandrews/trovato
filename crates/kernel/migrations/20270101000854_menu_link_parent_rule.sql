-- B400f: the parent of a menu link, checked wherever a link is written.
--
-- 1. No link is its own ancestor: a menu is a tree.
-- 2. A link's parent is on Live or on the link's own stage, so a Live link's
--    parent is on Live. Neither a link written under a parent elsewhere nor a
--    parent moved away from a link under it is stored.
--
-- The forms, a config import, a publish, an undo, an item's move between stages
-- and a plugin's own statement all write this table, so the rule is here, below
-- every one of them; what each says first (`MenuLink::parent_problem`) is for
-- the person. The trigger is deferred: a transaction may pass through a state
-- the rule refuses (a whole stage moved link by link), and only what it commits
-- counts.
--
-- Two transactions that each read an allowed tree could still store a loop
-- between them, so a commit that hangs a link, or moves one off a stage, takes
-- one lock first and reads after it what the others committed. It is taken at
-- the end of the transaction and held only for the commit. Under repeatable
-- read or serializable a transaction does not see those commits, so there a link
-- is refused: nothing in the kernel writes one so.
--
-- Nothing stored is changed. A loop or a parent on another stage from before
-- stays until somebody moves one of its links; a write that leaves the parent and
-- the stage as they are is not checked, so the links can still be renamed.
CREATE OR REPLACE FUNCTION menu_link_parent_rule() RETURNS TRIGGER AS $$
DECLARE
    live CONSTANT UUID := '0193a5a0-0000-7000-8000-000000000001';
    link RECORD;
    parent_stage UUID;
BEGIN
    IF TG_OP = 'UPDATE' THEN
        IF NEW.parent_id IS NOT DISTINCT FROM OLD.parent_id
           AND NEW.stage_id IS NOT DISTINCT FROM OLD.stage_id THEN
            RETURN NULL;
        END IF;
    ELSIF NEW.parent_id IS NULL THEN
        RETURN NULL;
    END IF;
    -- At the top level and on Live, which any link may hang under.
    IF NEW.parent_id IS NULL AND NEW.stage_id = live THEN
        RETURN NULL;
    END IF;

    IF current_setting('transaction_isolation') NOT IN ('read committed', 'read uncommitted') THEN
        RAISE EXCEPTION 'menu link % needs a read committed transaction: its parent cannot be checked in a % one', NEW.id, current_setting('transaction_isolation')
            USING ERRCODE = 'feature_not_supported', TABLE = 'menu_link';
    END IF;

    PERFORM pg_advisory_xact_lock(hashtext('menu_link_parent_rule'));

    -- The row as the transaction leaves it: a later statement may have changed
    -- or deleted it.
    SELECT m.id, m.parent_id, m.stage_id INTO link FROM menu_link m WHERE m.id = NEW.id;
    IF NOT FOUND THEN
        RETURN NULL;
    END IF;

    IF link.parent_id IS NOT NULL THEN
        PERFORM 1 FROM (
            WITH RECURSIVE above(id) AS (
                SELECT link.parent_id
                UNION
                SELECT m.parent_id FROM menu_link m JOIN above a ON m.id = a.id
                WHERE m.parent_id IS NOT NULL
            )
            SELECT a.id FROM above a WHERE a.id = link.id
        ) looped;
        IF FOUND THEN
            RAISE EXCEPTION 'menu link % would be its own ancestor', link.id
                USING ERRCODE = 'check_violation', CONSTRAINT = 'menu_link_no_loop',
                      TABLE = 'menu_link';
        END IF;
        SELECT m.stage_id INTO parent_stage FROM menu_link m WHERE m.id = link.parent_id;
        IF parent_stage <> live AND parent_stage <> link.stage_id THEN
            RAISE EXCEPTION 'the parent of menu link % is on another stage: a parent must be on Live or on the link''s own stage', link.id
                USING ERRCODE = 'check_violation', CONSTRAINT = 'menu_link_parent_stage',
                      TABLE = 'menu_link';
        END IF;
    END IF;

    IF link.stage_id <> live THEN
        PERFORM 1 FROM menu_link m WHERE m.parent_id = link.id AND m.stage_id <> link.stage_id;
        IF FOUND THEN
            RAISE EXCEPTION 'menu link % has links under it on another stage: a parent must be on Live or on the link''s own stage', link.id
                USING ERRCODE = 'check_violation', CONSTRAINT = 'menu_link_parent_stage',
                      TABLE = 'menu_link';
        END IF;
    END IF;
    RETURN NULL;
END;
$$ LANGUAGE plpgsql;

DO $$
BEGIN
    IF NOT EXISTS (SELECT 1 FROM pg_trigger
                   WHERE tgname = 'menu_link_parent' AND tgrelid = 'menu_link'::regclass) THEN
        CREATE CONSTRAINT TRIGGER menu_link_parent
            AFTER INSERT OR UPDATE OF parent_id, stage_id ON menu_link
            DEFERRABLE INITIALLY DEFERRED
            FOR EACH ROW EXECUTE FUNCTION menu_link_parent_rule();
    END IF;
END;
$$;
