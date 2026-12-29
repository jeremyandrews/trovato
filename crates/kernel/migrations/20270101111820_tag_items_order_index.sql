-- no-transaction
-- A category's tags in order (BG11 part 12): by weight, then label, then id,
-- one site at a time, read by keyset. The weight is read as the field index
-- reads a number (`trovato_field_numeric`, which gives NULL for a value that
-- is not one, so no stored value can make a write fail), and a weight that is
-- not a number sorts as 0.
--
-- Partial on `category_id IS NOT NULL`, which only a tag has, rather than on
-- `kind = 2`: the foreign key's cascade asks for `category_id = $1` alone,
-- which implies the first and not the second, and without an index it would
-- read the whole of `item` on every category delete.
--
-- CONCURRENTLY, alone in this no-transaction file, so building it does not
-- block writes to `item`.
CREATE INDEX CONCURRENTLY idx_item_tag_order
    ON item (category_id, tenant_id,
             (COALESCE(trovato_field_numeric(COALESCE(fields->'weight'->'value', fields->'weight')), 0)),
             title, id)
    WHERE category_id IS NOT NULL;
