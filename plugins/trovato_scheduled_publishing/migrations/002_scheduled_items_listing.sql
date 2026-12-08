-- Scheduled items listing, rewritten in the form the gather query builder reads
-- (B394).
--
-- 001 filtered on the raw SQL text `fields->>'field_publish_on'`. The builder
-- takes a filter field as a column name, or as a JSONB path when it starts with
-- `fields.`, so that text became a column that does not exist and the gather
-- answered 500. 001 also listed no columns for a table display, never looked at
-- `field_unpublish_on`, and declared no permission, so anyone could run it.
--
-- This migration lists the columns the table shows, matches an item scheduled
-- either way (a publish or an unpublish date), sorts soonest first, requires
-- `schedule publishing`, and gives the gather its own page at
-- /admin/content/scheduled.
--
-- Forward-only. Keys are set with jsonb_set and concatenation, so whatever else
-- a site changed in the row since 001 (a pager size, an empty text) is kept. A
-- row a site has already moved off 001's filter is left alone.

UPDATE gather_query
SET definition = jsonb_set(
        jsonb_set(
            jsonb_set(
                jsonb_set(
                    jsonb_set(definition, '{fields}', '[
                        {"field_name": "title", "table_alias": null, "label": "Title"},
                        {"field_name": "type", "table_alias": null, "label": "Type"},
                        {"field_name": "status", "table_alias": null, "label": "Status"},
                        {"field_name": "fields.field_publish_on", "table_alias": null, "label": "Publish on"},
                        {"field_name": "fields.field_unpublish_on", "table_alias": null, "label": "Unpublish on"},
                        {"field_name": "changed", "table_alias": null, "label": "Changed"}
                    ]'::jsonb),
                    '{filters}', '[]'::jsonb
                ),
                '{filter_groups}',
                '[
                    {"conjunction": "or", "filters": [
                        {"field": "fields.field_publish_on", "operator": "is_not_null", "value": null, "exposed": false, "exposed_label": null},
                        {"field": "fields.field_unpublish_on", "operator": "is_not_null", "value": null, "exposed": false, "exposed_label": null}
                    ]}
                ]'::jsonb
            ),
            '{sorts}',
            '[
                {"field": "fields.field_publish_on", "direction": "asc", "nulls": "last"},
                {"field": "fields.field_unpublish_on", "direction": "asc", "nulls": "last"}
            ]'::jsonb
        ),
        '{access}',
        '{"permission": "schedule publishing"}'::jsonb
    ),
    display = display || '{
        "routes": [
            {"path": "/admin/content/scheduled", "params": []}
        ]
    }'::jsonb,
    changed = EXTRACT(EPOCH FROM NOW())::bigint
WHERE query_id = 'scheduled_items'
  AND definition->'filters' @> '[{"field": "fields->>''field_publish_on''"}]'::jsonb;
