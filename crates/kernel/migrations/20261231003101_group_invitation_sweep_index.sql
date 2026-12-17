-- no-transaction
-- B599: the scheduled sweep of lapsed invitations (`expire_invitations`)
-- selects `kind = 'member' AND state = 'invited'` ordered by id. Without this
-- index it walks the primary key and filters, which at 1,000,000
-- relationships with 10,000 invitations reads the whole table on every tick
-- (2.8 s when nothing has lapsed); with it, only the invitations (8 ms).
-- Additive; the previous release ignores it. Built concurrently; a failed
-- build leaves an INVALID index under this name: DROP INDEX CONCURRENTLY
-- idx_group_relationship_invited, then rerun.
CREATE INDEX CONCURRENTLY idx_group_relationship_invited
    ON group_relationship (id)
    WHERE kind = 'member' AND state = 'invited';
