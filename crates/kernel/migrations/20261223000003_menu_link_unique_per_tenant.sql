-- Hosted tenancy part 3: a menu link path is unique per blog and menu, not
-- across the install. Two blogs may each link `/about` in their `main` menu.
-- (Tiles carry no uniqueness over their machine name, so need no change.)
CREATE UNIQUE INDEX IF NOT EXISTS uq_menu_link_tenant_path_menu_stage
    ON menu_link (tenant_id, path, menu_name, stage_id);
DROP INDEX IF EXISTS uq_menu_link_path_menu_stage;
