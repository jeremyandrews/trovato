-- B331: the 'category_admin_list' gather reads a table with no stage_id
-- column, so it must not be stage aware. Its seed left "stage_aware" unset,
-- which defaults to true, and the listing would fail on the missing column.
-- Forward-only migration; no rollback.

UPDATE gather_query
SET definition = jsonb_set(definition, '{stage_aware}', 'false'::jsonb)
WHERE query_id = 'category_admin_list';
