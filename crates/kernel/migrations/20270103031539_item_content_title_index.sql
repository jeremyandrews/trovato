-- no-transaction
-- Content by title (BG11 part 5c): the admin content list's title sort, and the
-- pages a menu link's form finds by the beginning of their title.
--
-- CONCURRENTLY, alone in this no-transaction file, so building it does not
-- block writes to `item`. If a build stops half way, `DROP INDEX CONCURRENTLY
-- idx_item_content_title`, then run the migrations again.
CREATE INDEX CONCURRENTLY idx_item_content_title
    ON item ((lower(title) COLLATE trovato_natural)) WHERE kind = 0;
