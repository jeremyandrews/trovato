-- B319: whether a translation started from a machine draft an editor then
-- reviewed and saved. Expand only: the previous release neither reads nor
-- writes the column, and the default keeps its inserts valid.
--
-- Does nothing where `item_translation` is the kernel's view (001 says why).
DO $move$
BEGIN
    IF (SELECT relkind FROM pg_class WHERE oid = to_regclass('item_translation')) = 'v' THEN
        RETURN;
    END IF;

    ALTER TABLE item_translation
        ADD COLUMN IF NOT EXISTS machine_draft BOOLEAN NOT NULL DEFAULT FALSE;
END;
$move$;
