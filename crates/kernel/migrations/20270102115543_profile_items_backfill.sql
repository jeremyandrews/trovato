-- no-transaction
-- Every account has a profile item, 3 of 3: the accounts there are (BG11 part
-- 14).
--
-- Runs the procedure of the first file, 10,000 accounts a batch, each batch
-- committed on its own. A procedure may commit only when nothing holds a
-- transaction around it, so this `CALL` is alone in a file that sqlx runs
-- outside one. Interrupted, it is run again when the upgrade is started again:
-- committed batches stay done, and it walks past them.
CALL profiles_for_accounts(10000);
