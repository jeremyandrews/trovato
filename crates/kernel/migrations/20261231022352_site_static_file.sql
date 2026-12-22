-- A site's own static files (BG85h, `file/site_static.rs`): what `/static/<path>`
-- answers on the site's addresses when STATIC_DIR has no file there. Written
-- only by `trovato site static import`. A new table and a trigger on it, so the
-- previous release runs unchanged beside them.
CREATE TABLE site_static_file (
    tenant_id UUID NOT NULL REFERENCES tenant(id) ON DELETE CASCADE,
    -- Relative, with `/` between its parts: `art/icon.svg`.
    path TEXT NOT NULL,
    -- The stored object. Each stored version has a URI of its own.
    uri TEXT NOT NULL UNIQUE,
    sha256 TEXT NOT NULL CHECK (sha256 ~ '^[0-9a-f]{64}$'),
    size BIGINT NOT NULL CHECK (size >= 0),
    changed TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (tenant_id, path)
);

-- The object of a row that goes, or that names another object now, is queued
-- for removal in the same transaction, whatever removes the row: an import, or
-- the cascade from a deleted site.
CREATE FUNCTION site_static_file_retire() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF TG_OP = 'DELETE' OR NEW.uri <> OLD.uri THEN
        INSERT INTO pending_file_erasure (uri) VALUES (OLD.uri)
        ON CONFLICT (uri) DO UPDATE SET next_attempt = now();
    END IF;
    RETURN NULL;
END;
$$;

CREATE TRIGGER site_static_file_retire
    AFTER DELETE OR UPDATE OF uri ON site_static_file
    FOR EACH ROW EXECUTE FUNCTION site_static_file_retire();
