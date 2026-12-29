-- Create item_translation table for field-level content translation.
-- Forward-only migration; no rollback.
--
-- Since 0.108.0 a translation is an item and `item_translation` is the kernel's
-- view of them, there before any plugin's migration runs. This file and the
-- three after it then do nothing.
DO $move$
BEGIN
    IF (SELECT relkind FROM pg_class WHERE oid = to_regclass('item_translation')) = 'v' THEN
        RETURN;
    END IF;

    CREATE TABLE IF NOT EXISTS item_translation (
        item_id UUID NOT NULL,
        language VARCHAR(12) NOT NULL,
        title TEXT NOT NULL DEFAULT '',
        fields JSONB NOT NULL DEFAULT '{}',
        created BIGINT NOT NULL DEFAULT EXTRACT(EPOCH FROM NOW())::bigint,
        changed BIGINT NOT NULL DEFAULT EXTRACT(EPOCH FROM NOW())::bigint,
        PRIMARY KEY (item_id, language)
    );
END;
$move$;
