-- no-transaction
-- A published author's newest content items (BG11p5).
--
-- `idx_item_author_published_created` serves the follow feed
-- (`docs/benchmarks/gather-relationships.md`, Q1 and Q4) as an index only scan
-- over `status = 1` rows. Every item listing now also filters `kind = 0`
-- (content), a predicate that index does not cover, so the planner abandons it
-- and falls back to a plan that scans far more of `item`.
--
-- This index is the same shape, partial on `status = 1 AND kind = 0`, so the
-- planner can prove the listing predicate from the index and keep the one
-- probe per followed author. The older index stays: BG11p5c decides whether
-- anything still needs it.
--
-- CONCURRENTLY, alone in this no-transaction file, so building it does not
-- block writes to `item`. It sorts after `20261231003300_item_kinds.sql`,
-- which adds `item.kind`.
CREATE INDEX CONCURRENTLY idx_item_author_content_published_created
    ON item (author_id, created DESC, id DESC) WHERE status = 1 AND kind = 0;
