-- Themes part (o1): each site's look is one theme, its site theme, stored
-- as revisions (`docs/design/themes.md`, "The site theme (part (o))").
--
-- Expand only. The previous release never reads these tables and goes on
-- writing `theme_default` and `theme_settings.*` in `site_config`; this
-- release writes those rows in step with every revision and records as a new
-- revision any it finds that differ, so a save on either release is kept.
-- Deleting a site deletes its theme.

-- One row per save, never changed: a trigger refuses every update, and only
-- the site's removal deletes one. `files` maps a path in the theme's folder
-- to its text; `sha256` is the hash of that map as stored.
CREATE TABLE site_theme_revision (
    id UUID PRIMARY KEY,
    tenant_id UUID NOT NULL REFERENCES tenant(id) ON DELETE CASCADE,
    revision BIGINT NOT NULL CHECK (revision > 0),
    created TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    note TEXT NOT NULL CHECK (char_length(note) <= 200),
    base_theme TEXT,
    files JSONB NOT NULL,
    sha256 TEXT NOT NULL CHECK (sha256 ~ '^[0-9a-f]{64}$'),
    UNIQUE (tenant_id, revision)
);

CREATE FUNCTION site_theme_revision_immutable() RETURNS trigger AS $$
BEGIN
    RAISE EXCEPTION 'a site theme revision is never changed; save a new one';
END;
$$ LANGUAGE plpgsql;

CREATE TRIGGER site_theme_revision_immutable
    BEFORE UPDATE ON site_theme_revision
    FOR EACH ROW EXECUTE FUNCTION site_theme_revision_immutable();

-- The revision each site renders: a pointer a save moves.
CREATE TABLE site_theme_live (
    tenant_id UUID PRIMARY KEY REFERENCES tenant(id) ON DELETE CASCADE,
    revision BIGINT NOT NULL,
    FOREIGN KEY (tenant_id, revision) REFERENCES site_theme_revision (tenant_id, revision)
);
