-- Feeds carry the full text by default (B664).
--
-- A feed that does not name `full_content` now carries each post in full, and
-- each entry is drawn from its whole item whatever columns the gather lists.
-- Both change the document of feeds whose stored config did not change, so
-- every gather that declares a feed is marked changed now: its `ETag` (which
-- hashes the gather's `changed`) and its `Last-Modified` (never older than
-- it) move, and a reader polling with either from before the upgrade gets the
-- new document instead of a `304` until the next post.
--
-- The new `changed` is a second past both the old one and the current second,
-- so it is later than every `Last-Modified` served before the upgrade, even
-- one from a post saved in the same second as this runs.
--
-- Nothing else is written: a stored `full_content: false` still means the
-- summary alone, and an absent one reads as true.
--
-- Compatible: `changed` only moves forward, and the previous release reads
-- it the same way.

UPDATE gather_query
SET changed = GREATEST(changed + 1, FLOOR(EXTRACT(EPOCH FROM NOW()))::bigint + 1)
WHERE display ? 'feed'
  AND jsonb_typeof(display->'feed') = 'object';
