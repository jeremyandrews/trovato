-- no-transaction
-- Content by the date of its last change, newest first (BG11 part 5c): the admin
-- content list, the content API and the dashboard, with no comment, tag or media
-- item to walk past. The id settles ties, as the statements do.
--
-- CONCURRENTLY, alone in this no-transaction file, so building it does not
-- block writes to `item`. If a build stops half way, `DROP INDEX CONCURRENTLY
-- idx_item_content_changed`, then run the migrations again.
CREATE INDEX CONCURRENTLY idx_item_content_changed
    ON item (changed DESC, id DESC) WHERE kind = 0;
