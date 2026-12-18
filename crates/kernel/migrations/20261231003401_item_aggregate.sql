-- BG11 part 7: the aggregate store and the tag index.
--
-- `item_aggregate` holds maintained counts, one row per name, key and access
-- scope. Every row is moved by delta inside an item write's own transaction
-- (`aggregate::apply`, called from `content::item_write::apply_row_effects`),
-- never by a trigger. Its first name is `tagged`: for each tag (key, its id)
-- the published Live content items holding it (scope `published`). Every key
-- names a per site thing (a tag is one site's); a key whose subject every
-- site shares is written `<tenant_id>:<name>`.
--
-- `item_tag_index` holds one row per published Live content item and tag it
-- holds: an ordered copy of the items' fields for the tag page, which reads it
-- by keyset (`(created, item_id) < ($c, $i)`), newest first. It is written by
-- the same item writes and is rebuildable from the fields.
--
-- New tables, empty, with their indexes built here: compatible with the
-- previous release, which never reads them. The rows of items already stored
-- are written by `trovato aggregates rebuild`, run once after the upgrade.
CREATE TABLE IF NOT EXISTS item_aggregate (
    name  TEXT   NOT NULL,
    key   TEXT   NOT NULL,
    scope TEXT   NOT NULL,
    value BIGINT NOT NULL,
    PRIMARY KEY (name, key, scope)
);

CREATE TABLE IF NOT EXISTS item_tag_index (
    tag_id    UUID   NOT NULL REFERENCES category_tag(id) ON DELETE CASCADE,
    item_id   UUID   NOT NULL REFERENCES item(id) ON DELETE CASCADE,
    created   BIGINT NOT NULL,
    tenant_id UUID   NOT NULL,
    PRIMARY KEY (item_id, tag_id)
);

-- The tag page: a tag's items, newest first, read by keyset. The site is in
-- the index so the read never visits the table.
CREATE INDEX IF NOT EXISTS item_tag_index_listing
    ON item_tag_index (tag_id, created DESC, item_id DESC) INCLUDE (tenant_id);
