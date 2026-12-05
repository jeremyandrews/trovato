-- no-transaction
-- Hosted tenancy part 6: a blog's proposal list, its count and its tool
-- filter read the blog's own proposals, newest first, without visiting every
-- other blog's. Built concurrently; a failed build leaves an INVALID index
-- under this name: DROP INDEX CONCURRENTLY tool_proposal_tenant_created_idx,
-- then rerun.
CREATE INDEX CONCURRENTLY tool_proposal_tenant_created_idx ON tool_proposal (tenant_id, created DESC);
