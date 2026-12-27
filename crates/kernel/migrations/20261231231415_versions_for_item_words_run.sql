-- no-transaction
-- Every item's words have a version, 2 of 2: the repair itself (BG167a).
--
-- Runs the procedure of the file before this one, 10,000 items a batch, each
-- batch committed on its own. A procedure may commit only when nothing holds a
-- transaction around it, so this `CALL` is alone in a file that sqlx runs
-- outside one. Interrupted, it is run again when the upgrade is started again:
-- committed batches stay done, and it walks past them.
CALL versions_for_item_words(10000);
