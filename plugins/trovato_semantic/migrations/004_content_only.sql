-- Embeddings are of content. This plugin used to hear of media items too and
-- kept a row for each; it no longer does, so nothing would ever remove those
-- rows. A queued job whose item has no row here is dropped by the worker, so
-- the text of an item removed below is not sent to the AI provider either.
DELETE FROM item_embed_state s
 USING item i
 WHERE i.id::text = s.item_key AND i.kind <> 0;

DO $$
BEGIN
    -- Only where pgvector is installed.
    IF to_regclass('item_embeddings') IS NOT NULL THEN
        DELETE FROM item_embeddings e
         USING item i
         WHERE i.id = e.item_id AND i.kind <> 0;
    END IF;
END;
$$;
