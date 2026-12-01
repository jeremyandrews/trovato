-- Widen site_config's primary key to (tenant_id, key) so a second tenant can
-- have its own row for a key the default tenant already set (BG4 part a).
--
-- Every existing row keeps its current (DEFAULT_TENANT_ID, key) identity: this
-- changes the key, not the data, so a single-tenant site's settings are
-- bit-for-bit unchanged after migrating.
ALTER TABLE site_config DROP CONSTRAINT site_config_pkey;
ALTER TABLE site_config ADD PRIMARY KEY (tenant_id, key);
