-- BG15w: a redirect source is stored without a trailing slash, the root
-- aside, as every writer now stores it
-- (`services::redirect::canonicalize_source`): the slashes at the end of the
-- path go, and a query after them is kept as it is (`/old/?a=1` is
-- `/old?a=1`; a slash inside the query stays). Where two rows of one site and
-- language then name one source, the newest is kept, as the plugin's 004 kept
-- the newest of a duplicated pair (two of one second: the higher id), and
-- each row dropped is written to the migration's log.
--
-- A file of its own, after the one that adds the columns, so the rewrite
-- holds only the locks of the rows it changes: requests keep finding their
-- redirects while it runs. It reads the table once; only the rows of a source
-- that has a trailing slash, and those that would collide with it, are
-- ranked, so a table with none is left as it is.
DO $$
DECLARE
    gone RECORD;
BEGIN
    FOR gone IN
        WITH bare AS (
            SELECT id, tenant_id, language, created,
                   source ~ '^[^?]+?/+(\?.*)?$' AS slashed,
                   regexp_replace(source, '^([^?]+?)/+(\?.*)?$', '\1\2') AS source
              FROM redirect
        ),
        groups AS (
            SELECT DISTINCT tenant_id, language, source FROM bare WHERE slashed
        ),
        ranked AS (
            SELECT b.id, row_number() OVER (
                       PARTITION BY b.tenant_id, b.source, b.language
                       ORDER BY b.created DESC, b.id DESC) AS rank
              FROM bare b
              JOIN groups g USING (tenant_id, language, source)
        )
        DELETE FROM redirect r
         USING ranked
         WHERE r.id = ranked.id AND ranked.rank > 1
        RETURNING r.id, r.source, r.destination
    LOOP
        RAISE NOTICE 'redirect % (% -> %) removed: a newer redirect has the same source once trailing slashes are dropped',
            gone.id, gone.source, gone.destination;
    END LOOP;

    UPDATE redirect
       SET source = regexp_replace(source, '^([^?]+?)/+(\?.*)?$', '\1\2')
     WHERE source ~ '^[^?]+?/+(\?.*)?$'
       AND source <> regexp_replace(source, '^([^?]+?)/+(\?.*)?$', '\1\2');
END $$;
