-- A menu link may lead to a telephone number (`tel:`), by the rule of
-- `menu::link_path`. The function of
-- 20270102131531_incompatible_menu_links_into_items_checks.sql, with that scheme
-- in its list. No stored link changes.
CREATE OR REPLACE FUNCTION menu_link_address_rule() RETURNS TRIGGER AS $$
DECLARE
    path CONSTANT TEXT := menu_link_written(NEW.fields);
BEGIN
    IF (TG_OP = 'INSERT' OR path IS DISTINCT FROM menu_link_written(OLD.fields))
       AND (path ~ '[[:cntrl:]]'
            OR (path ~* '^[[:space:]]*[a-z][a-z0-9+.-]*:' AND path !~* '^(https?|mailto|tel):'))
       AND COALESCE(current_setting('trovato.restoring_menu_link', TRUE), '') <> 'on' THEN
        RAISE EXCEPTION 'a menu link may lead to a path of this site or to an http, https, mailto or tel address'
            USING ERRCODE = 'check_violation';
    END IF;
    RETURN NULL;
END;
$$ LANGUAGE plpgsql;
