-- no-transaction
-- B298d: the membership lookup of a user's conversation inbox (the shipped
-- `inbox_query` gather: `exists` on group_relationship with kind = 'member',
-- the current user and state = 'active') reads this index, index only.
--
-- `idx_group_relationship_member` (kind, target_id, group_id) cannot serve it:
-- its predicate implies kind = 'member', so PostgreSQL drops that condition
-- from the index condition and the scan has no bound on the leading column,
-- reading the whole index (20,000 pages at 3.4 million rows). This one leads
-- with the user. Additive; the old index stays. Built concurrently; a failed build leaves an INVALID index under this name: DROP INDEX CONCURRENTLY idx_group_relationship_active_member, then rerun.
CREATE INDEX CONCURRENTLY idx_group_relationship_active_member
    ON group_relationship (target_id, group_id)
    WHERE kind = 'member' AND state = 'active';
