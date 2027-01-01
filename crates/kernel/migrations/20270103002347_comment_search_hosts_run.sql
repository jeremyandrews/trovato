-- no-transaction
-- Each comment has its own search entry, 7 of 8: the vectors of the items with
-- comments, without the words of their threads.
--
-- Runs the procedure of the file before this one, 10,000 items a batch, each batch
-- committed on its own, alone in a file that sqlx runs outside a transaction.
-- Interrupted, it is run again when the upgrade is started again.
CALL comment_search_hosts(10000);
