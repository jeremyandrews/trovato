-- BG79: every site is made with a menu, a tile and the record of the tile it
-- was given. A row of these tables goes with its site, as the site's domains,
-- roles, plugin choices and own types already do, instead of refusing the
-- site's deletion.
--
-- The previous release deletes no site and reads no foreign key, so it runs on
-- either shape.
-- trovato:contract 0.107.0: each constraint is replaced by the same one with ON DELETE CASCADE, which refuses no write the previous release makes
ALTER TABLE menu_link
    DROP CONSTRAINT IF EXISTS menu_link_tenant_id_fkey,
    ADD CONSTRAINT menu_link_tenant_id_fkey
        FOREIGN KEY (tenant_id) REFERENCES tenant(id) ON DELETE CASCADE;
ALTER TABLE tile
    DROP CONSTRAINT IF EXISTS tile_tenant_id_fkey,
    ADD CONSTRAINT tile_tenant_id_fkey
        FOREIGN KEY (tenant_id) REFERENCES tenant(id) ON DELETE CASCADE;
ALTER TABLE site_config
    DROP CONSTRAINT IF EXISTS site_config_tenant_id_fkey,
    ADD CONSTRAINT site_config_tenant_id_fkey
        FOREIGN KEY (tenant_id) REFERENCES tenant(id) ON DELETE CASCADE;
