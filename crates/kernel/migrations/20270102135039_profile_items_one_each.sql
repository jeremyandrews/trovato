-- no-transaction
-- Every account has a profile item, 2 of 3: one for each account, and the way
-- every reader finds it (BG11 part 14).
--
-- CONCURRENTLY, alone in this no-transaction file, so building it does not
-- block writes to `item`. If a build stops half way, `DROP INDEX CONCURRENTLY
-- idx_item_profile_author`, then run the migrations again.
-- trovato:contract 0.107.0: the index holds profile items alone, a kind the previous release has none of, so no write of it can break the rule
CREATE UNIQUE INDEX CONCURRENTLY idx_item_profile_author
    ON item (author_id) WHERE kind = 4;
