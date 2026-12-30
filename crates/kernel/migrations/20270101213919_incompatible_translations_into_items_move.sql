-- no-transaction
-- Translations become items, 2 of 3: the move itself (BG167).
--
-- Runs the procedure of `..._incompatible_translations_into_items.sql`, 10,000
-- translations a batch, each batch committed on its own. A procedure may commit
-- only when nothing holds a transaction around it, so this `CALL` is alone in a
-- file that sqlx runs outside one. Interrupted, it is run again when the upgrade
-- is started again: committed batches stay done, and it walks past them.
CALL translations_into_items(10000);
