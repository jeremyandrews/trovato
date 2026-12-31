-- no-transaction
-- Tags become items, 2 of 3: the move itself (BG11 part 13).
--
-- Runs the procedure of `..._incompatible_tags_into_items.sql`, 10,000 tags a
-- batch and then 10,000 links a batch, each batch committed on its own. A
-- procedure may commit only when nothing holds a transaction around it, so
-- this `CALL` is alone in a file that sqlx runs outside one. Interrupted, it
-- is run again when the upgrade is started again: committed batches stay
-- done, and it walks past them.
CALL tags_into_items(10000);
