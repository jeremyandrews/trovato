-- no-transaction
-- A category's tags by the start of their label (BG11 part 12), for the
-- autocomplete: a range of this index, case blind, read in its byte order.
--
-- CONCURRENTLY, alone in this no-transaction file, so building it does not
-- block writes to `item`.
CREATE INDEX CONCURRENTLY idx_item_tag_prefix
    ON item (category_id, tenant_id, lower(title) text_pattern_ops)
    WHERE category_id IS NOT NULL;
