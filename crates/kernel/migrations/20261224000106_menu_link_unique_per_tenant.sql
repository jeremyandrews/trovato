-- Hosted tenancy part 3: a menu link path is unique per blog and menu, not
-- across the install. Two blogs may each link `/about` in their `main` menu.
-- Every row already stored is unique under the narrower key, so it is unique
-- under this wider one. (Tiles carry no uniqueness over their machine name, so
-- need no change.)
--
-- trovato:contract 0.105.0: the old key `(path, menu_name, stage_id)` is no longer read or named by this tree; nothing in the previous release names it either, only the index itself is replaced
CREATE UNIQUE INDEX IF NOT EXISTS uq_menu_link_tenant_path_menu_stage
    ON menu_link (tenant_id, path, menu_name, stage_id);
DROP INDEX IF EXISTS uq_menu_link_path_menu_stage;
