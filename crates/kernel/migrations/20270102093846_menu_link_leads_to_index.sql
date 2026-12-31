-- no-transaction
-- The menu links by where they lead, a page's id or an address (BG15 part 20):
-- whether a menu has a link with an address already, asked of every link that is
-- written, and the links that go with a deleted page. An address is indexed by
-- its hash, since it may be longer than an index entry holds. By site first: every
-- site has a link to `/`.
--
-- CONCURRENTLY, alone in this no-transaction file, so building it does not
-- block writes to `item`.
CREATE INDEX CONCURRENTLY idx_item_menu_link_leads_to
    ON item (tenant_id, (md5(COALESCE(fields->'link'->>'target_item', fields->'link'->>'uri')))) WHERE kind = 7;
