-- Comments become items, 3 of 3: the checks and the end of the table (BG11
-- part 9).
--
-- Fails the upgrade, naming what is wrong, unless every comment is an item of
-- kind comment on its own host, with its author, site, status, dates, subject
-- and body, and one revision. Then it counts each host's comments, drops the
-- table with its triggers and `item.comment_count`, and leaves a view under the
-- old name with the old columns, which refuses every write.
DO $$
DECLARE
    wrong BIGINT;
    example UUID;
BEGIN
    SELECT count(*), (array_agg(c.id))[1] INTO wrong, example
    FROM comment c
    LEFT JOIN item i ON i.id = c.id AND i.kind = 1 AND i.host_id = c.item_id
    WHERE i.id IS NULL
       OR (i.author_id, i.tenant_id, i.created, i.changed)
          IS DISTINCT FROM (c.author_id, c.tenant_id, c.created, c.changed)
       OR i.status <> CASE WHEN c.status BETWEEN 0 AND 3 THEN c.status ELSE 0 END
       OR NULLIF(i.title, '') IS DISTINCT FROM NULLIF(c.subject, '')
       OR i.fields->'body'->>'value' IS DISTINCT FROM c.body
       OR (i.fields->'tombstone' IS NOT DISTINCT FROM 'true'::jsonb) <> c.tombstone;
    IF wrong > 0 THEN
        RAISE EXCEPTION 'the comments move left % comment(s) that are not items as they were, among them %', wrong, example;
    END IF;
    SELECT count(*), (array_agg(c.id))[1] INTO wrong, example
    FROM comment c JOIN item i ON i.id = c.id
    WHERE (SELECT count(*) FROM item_revision r WHERE r.item_id = i.id AND r.id = i.current_revision_id) <> 1;
    IF wrong > 0 THEN
        RAISE EXCEPTION 'the comments move left % comment(s) without a revision, among them %', wrong, example;
    END IF;
END
$$;

-- What each host shows and holds: `public` follows the thread, so a published
-- reply under a hidden comment, which nobody sees, is no longer counted.
INSERT INTO item_aggregate (name, key, scope, value)
SELECT 'comments', m.host_id::text, s.scope,
       count(*) FILTER (WHERE s.scope = 'all' OR m.visible)
FROM comment_move m CROSS JOIN (VALUES ('all'), ('public')) AS s(scope)
GROUP BY m.host_id, s.scope
ON CONFLICT (name, key, scope) DO UPDATE SET value = item_aggregate.value + EXCLUDED.value;

DROP PROCEDURE comments_into_items(INT);
DROP FUNCTION comment_move_segment(BIGINT);
DROP FUNCTION comment_move_number(TEXT);
DROP TABLE comment_move;

DROP TABLE comment;
DROP FUNCTION comment_search_update();
DROP FUNCTION set_comment_depth();
DROP FUNCTION update_item_comment_count();
DROP FUNCTION search_index_queue_comment();
ALTER TABLE item DROP COLUMN comment_count;

-- The old name, for what reads it: a site's own gathers and a plugin that
-- declared it. The columns are the table's, in its order.
CREATE VIEW comment AS
SELECT i.id,
       i.host_id AS item_id,
       (i.fields->>'parent')::uuid AS parent_id,
       i.author_id,
       COALESCE(i.fields->'body'->>'value', '') AS body,
       COALESCE(i.fields->'body'->>'format', 'filtered_html')::varchar(50) AS body_format,
       i.status,
       i.created,
       i.changed,
       (length(i.thread) - length(replace(i.thread, '.', '')))::smallint AS depth,
       i.tenant_id,
       NULLIF(i.title, '')::text AS subject,
       COALESCE(i.fields->'tombstone' = 'true'::jsonb, false) AS tombstone
FROM item i
WHERE i.kind = 1 AND i.host_id IS NOT NULL;
COMMENT ON VIEW comment IS 'The comment items under the columns of the table they replaced. Read only: comments are written as items.';
CREATE TRIGGER comment_read_only INSTEAD OF INSERT OR UPDATE OR DELETE ON comment
    FOR EACH ROW EXECUTE FUNCTION comment_read_only();

-- The moderation list, newest first, and its queues by status.
CREATE INDEX IF NOT EXISTS idx_item_comment_created
    ON item (created DESC, id DESC) WHERE kind = 1;
CREATE INDEX IF NOT EXISTS idx_item_comment_status
    ON item (tenant_id, status, created DESC, id DESC) WHERE kind = 1;
-- What answers a comment, for a gather on the old name that asks by parent.
CREATE INDEX IF NOT EXISTS idx_item_comment_parent
    ON item (((fields->>'parent')::uuid)) WHERE kind = 1;

ANALYZE item;
