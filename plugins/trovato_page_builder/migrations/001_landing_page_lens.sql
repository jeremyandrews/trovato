INSERT INTO lens_config (item_type, lens, config, changed)
SELECT 'landing_page', 'full', '{"fields":[{"field":"layout","label":"hidden"}]}', EXTRACT(EPOCH FROM NOW())::bigint
WHERE NOT EXISTS (SELECT 1 FROM item_type WHERE type = 'landing_page' AND plugin <> 'trovato_page_builder')
ON CONFLICT DO NOTHING;
