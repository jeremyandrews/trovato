-- no-transaction
-- The proposals about a profile (`tool_proposal_profile`), which every deletion of
-- an item looks for. Few proposals are, so the index is all but empty.
--
-- CONCURRENTLY, alone in this no-transaction file, so building it does not
-- block writes to `tool_proposal`. If a build stops half way, `DROP INDEX
-- CONCURRENTLY tool_proposal_profile_idx`, then run the migrations again.
CREATE INDEX CONCURRENTLY tool_proposal_profile_idx
    ON tool_proposal (profile_id) WHERE profile_id IS NOT NULL;
