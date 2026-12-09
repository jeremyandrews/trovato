-- Hosted tenancy part 9: a blog's own text formats.
--
-- `text_format` is the network's formats, what every row stored before this
-- is, and stays as it was (the previous release names `(format)` as its
-- `ON CONFLICT` arbiter). A blog's own format is a row of `blog_text_format`,
-- keyed `(tenant_id, format)`; deleting a blog deletes its formats. The
-- previous release never reads this table.
--
-- A blog's format can never leave HTML unfiltered: `filter` may be `escape` or
-- `html` only, which the database enforces whatever writes the row. `none`
-- (the trusted, unfiltered kind `full_html` uses) is the network's alone.
CREATE TABLE blog_text_format (
    tenant_id UUID NOT NULL REFERENCES tenant(id) ON DELETE CASCADE,
    format VARCHAR(64) NOT NULL CHECK (format ~ '^[a-z][a-z0-9_]*$'),
    name VARCHAR(255) NOT NULL,
    weight INTEGER NOT NULL DEFAULT 0,
    filter VARCHAR(16) NOT NULL CHECK (filter IN ('escape', 'html')),
    allowed_tags JSONB NOT NULL DEFAULT '[]'::jsonb,
    allowed_attributes JSONB NOT NULL DEFAULT '{}'::jsonb,
    convert_newlines BOOLEAN NOT NULL DEFAULT FALSE,
    convert_urls BOOLEAN NOT NULL DEFAULT FALSE,
    created BIGINT NOT NULL,
    changed BIGINT NOT NULL,
    PRIMARY KEY (tenant_id, format)
);

-- A blog's format never shadows a network name, and a network format never
-- takes a name a blog already owns, under a lock per name.
CREATE FUNCTION blog_text_format_no_shadow() RETURNS trigger AS $$
BEGIN
    PERFORM pg_advisory_xact_lock(hashtext('text_format:' || NEW.format));
    IF TG_TABLE_NAME = 'blog_text_format' THEN
        IF EXISTS (SELECT 1 FROM text_format WHERE format = NEW.format) THEN
            RAISE EXCEPTION 'text format % is a network format', NEW.format
                USING ERRCODE = 'unique_violation';
        END IF;
    ELSIF EXISTS (SELECT 1 FROM blog_text_format WHERE format = NEW.format) THEN
        RAISE EXCEPTION 'text format % is a blog''s own format', NEW.format
            USING ERRCODE = 'unique_violation';
    END IF;
    RETURN NEW;
END;
$$ LANGUAGE plpgsql;

CREATE TRIGGER blog_text_format_no_shadow
    BEFORE INSERT OR UPDATE OF format ON blog_text_format
    FOR EACH ROW EXECUTE FUNCTION blog_text_format_no_shadow();
CREATE TRIGGER text_format_no_shadow
    BEFORE INSERT OR UPDATE OF format ON text_format
    FOR EACH ROW EXECUTE FUNCTION blog_text_format_no_shadow();
