-- Each comment has its own search entry, 8 of 8: what only the move needed goes.
--
-- trovato:contract 0.107.0: no release reads these but the triggers, which this file replaces, and the files before it

-- A write that is running has read the functions as they are, and the table.
LOCK TABLE item IN SHARE ROW EXCLUSIVE MODE;

-- A write of comments queues each host for the static search index, which holds a
-- host's page with its comments, and leaves the host's row alone.
CREATE OR REPLACE FUNCTION comment_hosts_written(p_hosts UUID[]) RETURNS VOID LANGUAGE plpgsql AS $$
DECLARE
    host UUID;
BEGIN
    IF p_hosts IS NULL OR current_setting('trovato.comment_move', true) = 'on' THEN
        RETURN;
    END IF;
    -- A host deleted with its comments is no longer here.
    FOR host IN SELECT id FROM item WHERE id = ANY(p_hosts) ORDER BY id LOOP
        PERFORM search_index_queue_put(host, NULL, 1::smallint, 'comment');
    END LOOP;
END;
$$;

DROP TABLE comment_search_host_left;
DROP PROCEDURE comment_search_hosts(INT);
DROP PROCEDURE comment_search_entries(INT);
DROP FUNCTION comment_words(UUID);
