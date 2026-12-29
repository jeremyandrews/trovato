-- no-transaction
-- A slug is unique in its category on its site (BG11 part 12), and a tag is
-- found by its slug in one index read. Both stored shapes of a text value are
-- read, a bare value and the older `{"value": ...}` wrapper, as
-- `gather/field_sql.rs` reads them. A tag without a slug has none here.
--
-- CONCURRENTLY, alone in this no-transaction file, so building it does not
-- block writes to `item`.
-- trovato:contract 0.107.0: unique over `item.category_id`, which the previous release never writes, so none of its writes can break it
CREATE UNIQUE INDEX CONCURRENTLY idx_item_tag_slug
    ON item (category_id, tenant_id, (COALESCE(fields->'slug'->>'value', fields->>'slug')))
    WHERE category_id IS NOT NULL;
