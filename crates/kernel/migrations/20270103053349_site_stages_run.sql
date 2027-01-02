-- no-transaction
-- BG57s9: every site has its own stages, 2 of 4: what each site has in a network
-- stage moves to the site's own copy.
--
-- Runs the procedure of the file before this one, 5,000 items a batch with what each
-- holds, each batch committed on its own. A procedure may commit only when nothing holds a
-- transaction around it, so this `CALL` is alone in a file that sqlx runs outside
-- one. Interrupted, it is run again when the upgrade is started again, and moves
-- only what has not moved yet.
CALL stages_to_their_sites(5000);
