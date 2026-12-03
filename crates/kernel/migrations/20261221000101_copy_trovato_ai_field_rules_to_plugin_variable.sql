-- B374: trovato_ai reads its field rules through the plugin variables host
-- interface, which stores a plugin's setting as `plugin.{plugin}.{key}`. An
-- earlier release read a row keyed `trovato_ai.field_rules`. Copy that row to
-- the namespaced key, for each tenant that has one, unless the namespaced key
-- is already set. The old row is left in place. Safe to run again: a second
-- run finds the namespaced key present and copies nothing.
INSERT INTO site_config (tenant_id, key, value)
SELECT tenant_id, 'plugin.trovato_ai.field_rules', value
FROM site_config
WHERE key = 'trovato_ai.field_rules'
ON CONFLICT (tenant_id, key) DO NOTHING;
