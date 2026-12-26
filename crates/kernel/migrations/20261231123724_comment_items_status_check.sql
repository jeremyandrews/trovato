-- The check of `20261231094242_comment_items.sql` over the rows there are
-- (BG11 part 8).
--
-- No screen offers an item a status of 2 or 3, but the API stored whatever
-- number it was sent. Such a row was shown to nobody: every reader asks for
-- `status = 1`. It becomes what it was treated as, unpublished, so that its
-- next save is not refused. Validating reads the table under a lock that lets
-- reads and writes through.
UPDATE item SET status = 0 WHERE status IN (2, 3) AND kind <> 1;

ALTER TABLE item VALIDATE CONSTRAINT item_status_of_kind;
