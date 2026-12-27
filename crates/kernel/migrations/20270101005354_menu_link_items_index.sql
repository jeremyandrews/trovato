-- no-transaction
-- The links of a menu (BG15 part 18): what a menu's load starts from, and what
-- says whether a menu may be deleted or renamed.
--
-- CONCURRENTLY, alone in this no-transaction file, so building it does not
-- block writes to `item`.
CREATE INDEX CONCURRENTLY idx_item_menu_links
    ON item (tenant_id, menu_name, id) WHERE kind = 7;
