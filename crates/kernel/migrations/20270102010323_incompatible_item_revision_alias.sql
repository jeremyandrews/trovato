-- BG15x: an item's web address is a value of its revision.
--
-- Incompatible with the previous release, which edits an item's Live address
-- from a stage and releases every claim of an item it does not recognise
-- (the alias claims below among them): stop every server of it before this
-- runs (UPGRADING.md).
--
-- * `item_revision.alias` is the address the revision gave its item in the
--   item's own language. NULL is "not recorded", which every revision saved
--   before this part is: no stored revision is rewritten. The empty string
--   is "no address".
-- * `url_alias` is the lookup index of those values. `item_id` is the item a
--   row's `source` (`/item/{id}`) names on the row's site, NULL for the
--   address of a config page (a gather route, a form) or of an item that is
--   gone; `revision_id` is the revision whose value the row indexes, NULL for
--   an item's extra addresses (rows beside the canonical one) and for
--   translations' addresses.
-- * Every address of an item is claimed in `item_unique`, with the item type
--   `*` and the field `alias:<language>`, whatever writes the row (the
--   triggers below): no two items hold one address in any mix of Live and
--   open stages. A config page's address is refused when an item claims it.
--   A claim goes when no row of its item holds the address any more.
--
-- Where a stage row and a Live row of two items already hold one address,
-- Live gets the claim; the stage row stays, a warning names it, and the
-- publish review reports it as it reports such a conflict. The index on
-- `(item_id, language, stage_id)` is built concurrently by the next file.

ALTER TABLE item_revision ADD COLUMN IF NOT EXISTS alias VARCHAR(255);

ALTER TABLE url_alias
    ADD COLUMN IF NOT EXISTS item_id UUID REFERENCES item(id) ON DELETE CASCADE,
    ADD COLUMN IF NOT EXISTS revision_id UUID;

-- The backfill names items only; it is no change to an item's search text.
ALTER TABLE url_alias DISABLE TRIGGER url_alias_search_index_queue;

UPDATE url_alias a SET item_id = i.id
FROM item i
WHERE a.source ~ '^/item/[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}$'
  AND i.id = substring(a.source FROM 7)::uuid
  AND i.tenant_id = a.tenant_id;

-- The current values: on the item's own stage, its newest row in its
-- language is its current revision's; on another stage, the newest such row
-- is the stage's pending revision's, when the stage has one.
UPDATE url_alias a SET revision_id = c.revision_id
FROM (
    SELECT DISTINCT ON (u.item_id, u.stage_id) u.id,
           CASE WHEN u.stage_id = i.stage_id THEN i.current_revision_id
                ELSE p.revision_id END AS revision_id
    FROM url_alias u
    JOIN item i ON i.id = u.item_id
    LEFT JOIN stage_item_revision p ON p.item_id = u.item_id AND p.stage_id = u.stage_id
    WHERE u.language = i.language
    ORDER BY u.item_id, u.stage_id, u.created DESC, u.id DESC
) c
WHERE a.id = c.id AND c.revision_id IS NOT NULL;

ALTER TABLE url_alias ENABLE TRIGGER url_alias_search_index_queue;

-- The claims, Live's first, then each stage's oldest first.
INSERT INTO item_unique (tenant_id, item_type, field, value_key, item_id, stage_id)
SELECT a.tenant_id, '*', 'alias:' || a.language, 'v:' || a.alias, a.item_id,
       NULLIF(a.stage_id, '0193a5a0-0000-7000-8000-000000000001'::uuid)
FROM url_alias a
WHERE a.item_id IS NOT NULL
ORDER BY (a.stage_id = '0193a5a0-0000-7000-8000-000000000001'::uuid) DESC, a.created, a.id
ON CONFLICT DO NOTHING;

DO $$
DECLARE
    lost RECORD;
BEGIN
    FOR lost IN
        SELECT a.id, a.alias, a.language, a.stage_id, a.item_id, u.item_id AS holder
        FROM url_alias a
        JOIN item_unique u ON u.tenant_id = a.tenant_id AND u.item_type = '*'
             AND u.field = 'alias:' || a.language AND u.value_key = 'v:' || a.alias
        WHERE a.item_id IS NOT NULL AND u.item_id <> a.item_id
        ORDER BY a.id
    LOOP
        RAISE WARNING 'url_alias %: % (%) on stage % of item % is claimed by item %; the row stays and the publish review reports it',
            lost.id, lost.alias, lost.language, lost.stage_id, lost.item_id, lost.holder;
    END LOOP;
END;
$$;

-- `item_id` follows `source`, whatever writes the row.
CREATE OR REPLACE FUNCTION url_alias_item() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    NEW.item_id := NULL;
    IF NEW.source ~ '^/item/[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}$' THEN
        SELECT i.id INTO NEW.item_id FROM item i
        WHERE i.id = substring(NEW.source FROM 7)::uuid AND i.tenant_id = NEW.tenant_id;
    END IF;
    RETURN NEW;
END;
$$;

DROP TRIGGER IF EXISTS url_alias_item ON url_alias;
CREATE TRIGGER url_alias_item
    BEFORE INSERT OR UPDATE OF source, tenant_id ON url_alias
    FOR EACH ROW EXECUTE FUNCTION url_alias_item();

-- An item's row claims its address; the claim of an address no row of the
-- item holds any more goes. A refusal is a unique violation named
-- `url_alias_claimed`, which the kernel reads as the field's `unique` error.
CREATE OR REPLACE FUNCTION url_alias_claim() RETURNS trigger
LANGUAGE plpgsql AS $$
DECLARE
    live CONSTANT UUID := '0193a5a0-0000-7000-8000-000000000001';
    holder UUID;
    released INTEGER;
BEGIN
    IF TG_OP IN ('INSERT', 'UPDATE') THEN
        IF NEW.item_id IS NOT NULL THEN
            FOR attempt IN 1..3 LOOP
                INSERT INTO item_unique (tenant_id, item_type, field, value_key, item_id, stage_id)
                VALUES (NEW.tenant_id, '*', 'alias:' || NEW.language, 'v:' || NEW.alias,
                        NEW.item_id, NULLIF(NEW.stage_id, live))
                ON CONFLICT DO NOTHING;
                -- Held shared until commit: a release of the key waits until
                -- this row is visible before it decides the key is unheld.
                SELECT u.item_id INTO holder FROM item_unique u
                WHERE u.tenant_id = NEW.tenant_id AND u.item_type = '*'
                  AND u.field = 'alias:' || NEW.language AND u.value_key = 'v:' || NEW.alias
                FOR SHARE;
                EXIT WHEN holder IS NOT NULL;
            END LOOP;
            IF holder IS DISTINCT FROM NEW.item_id THEN
                RAISE EXCEPTION 'the address % (%) is another item''s', NEW.alias, NEW.language
                    USING ERRCODE = 'unique_violation', CONSTRAINT = 'url_alias_claimed';
            END IF;
            -- An address the item holds on Live is Live's claim.
            IF NEW.stage_id = live THEN
                UPDATE item_unique u SET stage_id = NULL
                WHERE u.tenant_id = NEW.tenant_id AND u.item_type = '*'
                  AND u.field = 'alias:' || NEW.language AND u.value_key = 'v:' || NEW.alias
                  AND u.stage_id IS NOT NULL;
            END IF;
        ELSIF (TG_OP = 'INSERT' OR OLD.alias IS DISTINCT FROM NEW.alias
               OR OLD.language IS DISTINCT FROM NEW.language
               OR OLD.item_id IS NOT NULL)
              AND EXISTS (SELECT 1 FROM item_unique u
                          WHERE u.tenant_id = NEW.tenant_id AND u.item_type = '*'
                            AND u.field = 'alias:' || NEW.language
                            AND u.value_key = 'v:' || NEW.alias) THEN
            RAISE EXCEPTION 'the address % (%) is an item''s', NEW.alias, NEW.language
                USING ERRCODE = 'unique_violation', CONSTRAINT = 'url_alias_claimed';
        END IF;
    END IF;
    IF TG_OP IN ('UPDATE', 'DELETE') AND OLD.item_id IS NOT NULL THEN
        -- The key first, so a write that claims it (and holds it shared)
        -- has committed before the check below, which reads a snapshot of
        -- its own and so sees that write's row.
        PERFORM 1 FROM item_unique u
        WHERE u.tenant_id = OLD.tenant_id AND u.item_type = '*'
          AND u.field = 'alias:' || OLD.language AND u.value_key = 'v:' || OLD.alias
          AND u.item_id = OLD.item_id
        FOR UPDATE;
        DELETE FROM item_unique u
        WHERE u.tenant_id = OLD.tenant_id AND u.item_type = '*'
          AND u.field = 'alias:' || OLD.language AND u.value_key = 'v:' || OLD.alias
          AND u.item_id = OLD.item_id
          AND NOT EXISTS (SELECT 1 FROM url_alias a
                          WHERE a.item_id = OLD.item_id AND a.language = OLD.language
                            AND a.alias = OLD.alias AND a.tenant_id = OLD.tenant_id);
        GET DIAGNOSTICS released = ROW_COUNT;
        -- Another item's row the upgrade left at the address without its
        -- claim (a stage's, where Live held it) takes the claim over, Live's
        -- first, then the oldest: the address stays held.
        IF released > 0 THEN
            INSERT INTO item_unique (tenant_id, item_type, field, value_key, item_id, stage_id)
            SELECT a.tenant_id, '*', 'alias:' || a.language, 'v:' || a.alias, a.item_id,
                   NULLIF(a.stage_id, live)
            FROM url_alias a
            WHERE a.tenant_id = OLD.tenant_id AND a.alias = OLD.alias
              AND a.language = OLD.language AND a.item_id IS NOT NULL
              AND a.item_id <> OLD.item_id
            ORDER BY (a.stage_id = live) DESC, a.created, a.id
            LIMIT 1
            ON CONFLICT DO NOTHING;
        END IF;
    END IF;
    RETURN NULL;
END;
$$;

DROP TRIGGER IF EXISTS url_alias_claim ON url_alias;
CREATE TRIGGER url_alias_claim
    AFTER INSERT OR DELETE OR UPDATE OF source, alias, language, stage_id, tenant_id, item_id
    ON url_alias
    FOR EACH ROW EXECUTE FUNCTION url_alias_claim();

-- The address item `p_item` has on `p_stage` (its own stage when NULL) in
-- its language: the value a revision saved there records when the save does
-- not change it. On another stage than the item's own, the stage's row (one a
-- revision wrote there: another is an extra address of the stage), or
-- nothing when the stage removed the address (a deletion record of the
-- item's row), or the item's own; the empty string when it has none.
CREATE OR REPLACE FUNCTION item_alias_value(p_item UUID, p_stage UUID) RETURNS VARCHAR
LANGUAGE sql STABLE AS $$
    WITH i AS (
        SELECT id, language, stage_id, COALESCE(p_stage, stage_id) AS stage
        FROM item WHERE id = p_item
    ),
    own AS (
        SELECT a.id, a.alias FROM url_alias a, i
        WHERE a.item_id = i.id AND a.language = i.language AND a.stage_id = i.stage_id
        ORDER BY a.created DESC, a.id DESC LIMIT 1
    )
    SELECT COALESCE(
        (SELECT a.alias FROM url_alias a, i
         WHERE i.stage <> i.stage_id AND a.item_id = i.id AND a.language = i.language
           AND a.stage_id = i.stage AND a.revision_id IS NOT NULL
         ORDER BY a.created DESC, a.id DESC LIMIT 1),
        (SELECT CASE WHEN i.stage <> i.stage_id AND EXISTS (
                         SELECT 1 FROM stage_deletion d
                         WHERE d.stage_id = i.stage AND d.entity_type = 'url_alias'
                           AND d.entity_id = own.id::text)
                     THEN '' ELSE own.alias END
         FROM own, i),
        '')
$$;

-- An address written before its item (a config import writes the alias of
-- an item it creates later in the same run) names the item once it exists,
-- and claims its address then.
CREATE OR REPLACE FUNCTION item_url_alias_adopt() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    UPDATE url_alias SET item_id = NEW.id
    WHERE source = '/item/' || NEW.id::text AND tenant_id = NEW.tenant_id AND item_id IS NULL;
    RETURN NULL;
END;
$$;

DROP TRIGGER IF EXISTS item_url_alias_adopt ON item;
CREATE TRIGGER item_url_alias_adopt
    AFTER INSERT ON item
    FOR EACH ROW EXECUTE FUNCTION item_url_alias_adopt();

-- A version `keep_item_words` (BG167a) writes records the item's address
-- on its own stage as it is then, as every other revision saved from now on
-- does: the address the words had. The rest of the function is unchanged.
CREATE OR REPLACE FUNCTION keep_item_words(
    p_items UUID[], p_revisions UUID[], p_at BIGINT, p_log TEXT,
    p_always BOOLEAN DEFAULT FALSE, p_state TEXT DEFAULT NULL
) RETURNS BIGINT LANGUAGE plpgsql AS $$
DECLARE
    kept BIGINT;
BEGIN
    WITH unkept AS MATERIALIZED (
        SELECT i.id, n.revision, i.author_id, i.title, i.status, i.fields, i.tenant_id,
               i.retention_days,
               CASE WHEN p_always THEN p_state ELSE c.moderation_state END AS moderation_state,
               COALESCE(p.published_at, c.created) AS at, COALESCE(p.publish_order, c.id) AS ord
        FROM unnest(p_items, p_revisions) AS n(item, revision)
        JOIN item i ON i.id = n.item
        LEFT JOIN item_revision c ON c.id = i.current_revision_id
        LEFT JOIN stage_published_revision p ON p.revision_id = c.id
        WHERE p_always OR c.id IS NULL OR c.title IS DISTINCT FROM i.title
           OR c.fields IS DISTINCT FROM i.fields
    ), beside AS (
        SELECT u.*, (
            SELECT min(h.at) FROM (
                SELECT r.created AS at, r.id AS ord FROM item_revision r
                WHERE r.item_id = u.id AND r.stage_id IS NULL
                UNION ALL
                SELECT s.published_at, s.publish_order FROM stage_published_revision s
                WHERE s.item_id = u.id
            ) h WHERE u.at IS NULL OR (h.at, h.ord) > (u.at, u.ord)
        ) AS ahead
        FROM unkept u
    ), placed AS (
        SELECT b.*, COALESCE((d.at, b.revision) <= (b.at, b.ord), FALSE) AS follows, d.at AS dated
        FROM beside b
        CROSS JOIN LATERAL (SELECT LEAST(p_at, b.ahead - 1) AS at) d
    ), made AS (
        INSERT INTO item_revision (id, item_id, author_id, title, status, fields, created, log,
                                   moderation_state, tenant_id, retention_days, alias)
        SELECT CASE WHEN p.follows
                    -- An id just above it: its last 8 digits, which are random,
                    -- become larger ones. Not simply the next id, because the
                    -- items one publish made current share its `ord`.
                    THEN (left(p.ord::text, 28) || lpad(to_hex(
                        (l.digits + 1 + floor(random() * (4294967295 - l.digits))::bigint)
                        & 4294967295), 8, '0'))::uuid
                    ELSE p.revision END,
               p.id,
               COALESCE((SELECT s.id FROM users s
                         WHERE s.tenant_id = p.tenant_id AND s.service_kind = 'system'),
                        p.author_id),
               p.title, p.status, p.fields,
               CASE WHEN p.follows THEN p.at ELSE p.dated END,
               p_log, p.moderation_state, p.tenant_id, p.retention_days,
               item_alias_value(p.id, NULL)
        FROM placed p
        CROSS JOIN LATERAL (
            SELECT ('x' || right(p.ord::text, 8))::bit(32)::bigint AS digits) l
        RETURNING id, item_id
    )
    UPDATE item i SET current_revision_id = made.id FROM made WHERE i.id = made.item_id;
    GET DIAGNOSTICS kept = ROW_COUNT;
    RETURN kept;
END;
$$;
