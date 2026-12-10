-- Scheduled items listing, rewritten in the form the gather query builder reads
-- (B394).
--
-- 001 filtered on the raw SQL text `fields->>'field_publish_on'`. The gather
-- service validates a filter field as a column name, or a JSONB path when it
-- starts with `fields.`, and rejects that text with "Filter field ... contains
-- invalid characters", which the route answers as a 500. 001 also listed no
-- columns for a table display, never looked at `field_unpublish_on`, and
-- declared no permission, so anyone could run it.
--
-- This migration lists the columns the table shows, matches an item scheduled
-- either way (a publish or an unpublish date), orders by the publish date and
-- then the unpublish date, requires `schedule publishing`, and gives the gather
-- its own page at /admin/content/scheduled.
--
-- Forward-only, and it repairs only what is still as 001 left it. Each key is
-- decided on its own, so whatever a site changed since 001 is kept: a column
-- list that is not empty, the filters the site added, a sort it chose, a
-- permission it set, a route it moved. Only 001's broken filter is removed.

UPDATE gather_query
SET definition = definition || jsonb_build_object(
        'fields',
        CASE
            WHEN jsonb_typeof(definition->'fields') = 'array'
                 AND jsonb_array_length(definition->'fields') > 0
            THEN definition->'fields'
            ELSE '[
                {"field_name": "title", "table_alias": null, "label": "Title"},
                {"field_name": "type", "table_alias": null, "label": "Type"},
                {"field_name": "status", "table_alias": null, "label": "Status"},
                {"field_name": "fields.field_publish_on", "table_alias": null, "label": "Publish on"},
                {"field_name": "fields.field_unpublish_on", "table_alias": null, "label": "Unpublish on"},
                {"field_name": "changed", "table_alias": null, "label": "Changed"}
            ]'::jsonb
        END,
        'filters',
        COALESCE(
            (SELECT jsonb_agg(f)
               FROM jsonb_array_elements(definition->'filters') AS f
              WHERE f->>'field' IS DISTINCT FROM 'fields->>''field_publish_on'''),
            '[]'::jsonb
        ),
        'filter_groups',
        CASE
            WHEN definition->'filters' @> '[{"field": "fields->>''field_publish_on''"}]'::jsonb
            THEN COALESCE(
                CASE WHEN jsonb_typeof(definition->'filter_groups') = 'array'
                     THEN definition->'filter_groups' END,
                '[]'::jsonb
            ) || '[
                {"conjunction": "or", "filters": [
                    {"field": "fields.field_publish_on", "operator": "is_not_null", "value": null, "exposed": false, "exposed_label": null},
                    {"field": "fields.field_unpublish_on", "operator": "is_not_null", "value": null, "exposed": false, "exposed_label": null}
                ]}
            ]'::jsonb
            ELSE COALESCE(definition->'filter_groups', '[]'::jsonb)
        END,
        'sorts',
        CASE
            WHEN definition->'sorts' = '[{"field": "created", "direction": "desc", "nulls": null}]'::jsonb
            THEN '[
                {"field": "fields.field_publish_on", "direction": "asc", "nulls": "last"},
                {"field": "fields.field_unpublish_on", "direction": "asc", "nulls": "last"}
            ]'::jsonb
            ELSE definition->'sorts'
        END,
        'access',
        CASE WHEN jsonb_typeof(definition->'access') = 'object'
             THEN definition->'access' ELSE '{}'::jsonb END
            || CASE WHEN COALESCE(definition->'access'->>'permission', '') = ''
                    THEN '{"permission": "schedule publishing"}'::jsonb
                    ELSE '{}'::jsonb END
    ),
    display = display || jsonb_build_object(
        'routes',
        CASE
            WHEN jsonb_typeof(display->'routes') = 'array'
                 AND jsonb_array_length(display->'routes') > 0
            THEN display->'routes'
            ELSE '[{"path": "/admin/content/scheduled", "params": []}]'::jsonb
        END
    ),
    changed = EXTRACT(EPOCH FROM NOW())::bigint
WHERE query_id = 'scheduled_items';
