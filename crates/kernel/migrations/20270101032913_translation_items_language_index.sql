-- no-transaction
-- One translation of an item in a language, in the whole site, and the way every
-- reader finds it (BG167).
--
-- CONCURRENTLY, alone in this no-transaction file, so building it does not
-- block writes to `item`. If a build stops half way, `DROP INDEX CONCURRENTLY
-- idx_item_translation_language`, then run the migrations again.
-- trovato:contract 0.107.0: the index holds translation items alone, a kind the previous release has none of, so no write of it can break the rule
CREATE UNIQUE INDEX CONCURRENTLY idx_item_translation_language
    ON item (host_id, language) WHERE kind = 8;
