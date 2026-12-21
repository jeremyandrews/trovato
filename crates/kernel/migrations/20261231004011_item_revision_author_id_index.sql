-- no-transaction
-- The revisions an account wrote. `item_revision.author_id` references
-- `users(id)` with no index, so deleting one user made PostgreSQL scan every
-- revision to check the foreign key: deleting 20,000 seeded users in
-- `group_conversation_plan_test` took minutes once other tests had left
-- revisions behind, and an account deletion on a large site does the same scan.
--
-- CONCURRENTLY, alone in this no-transaction file, so building it does not
-- block writes to `item_revision`.
CREATE INDEX CONCURRENTLY idx_item_revision_author_id
    ON item_revision (author_id);
