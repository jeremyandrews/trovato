-- no-transaction
-- Each comment has its own search entry, 4 of 9: the entries of the comments that
-- are there.
--
-- Runs the procedure of the file before this one, 10,000 comments a batch, each
-- batch committed on its own. A procedure may commit only when nothing holds a
-- transaction around it, so this `CALL` is alone in a file that sqlx runs outside
-- one. Interrupted, it is run again when the upgrade is started again, and writes
-- only what is not written yet.
CALL comment_search_entries(10000);
