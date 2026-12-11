-- no-transaction
-- The sitemap's chunks (B501).
--
-- `/sitemap-items-<n>.xml` reads one chunk of a blog's published Live items by
-- a range on `(changed DESC, id DESC)` and a limit, and the boundary list that
-- says where each chunk starts walks the same rows once for every 50,000th key.
-- `tenant_id` and `stage_id` lead because every sitemap read names one blog and
-- one stage, so the rows come out of the index already in sitemap order; `type`
-- is carried so the walk, which leaves out the types set to stay out of the
-- sitemap, is an index only scan. Partial on `status = 1`, the only rows listed.
--
-- CONCURRENTLY, alone in this no-transaction file, so building it does not
-- block writes to `item`. Additive: the previous release neither needs nor
-- notices it.
CREATE INDEX CONCURRENTLY idx_item_sitemap
    ON item (tenant_id, stage_id, changed DESC, id DESC) INCLUDE (type) WHERE status = 1;
