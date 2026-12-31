-- no-transaction
-- A site's tool invocations, newest first (BG57s26): the report's pages from
-- either end, the names of the tools called there, and the rows that go with a
-- deleted site.
--
-- CONCURRENTLY, alone in this no-transaction file, so building it does not
-- block writes to `tool_invocation`.
CREATE INDEX CONCURRENTLY idx_tool_invocation_site
    ON tool_invocation (tenant_id, created DESC, id DESC) INCLUDE (tool);
