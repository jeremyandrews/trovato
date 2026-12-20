-- Image sets (B478h): a named list of widths and formats of one image, for
-- `srcset`. Each width and format is a style the kernel synthesises in memory
-- (`<set>_<width>_<format>`), so a set writes no row to `image_style`.
-- Forward-only migration; no rollback.

CREATE TABLE IF NOT EXISTS image_set (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    name VARCHAR(64) NOT NULL UNIQUE,
    label VARCHAR(255) NOT NULL,
    -- Widths in pixels, a JSON array of integers.
    widths JSONB NOT NULL DEFAULT '[]',
    -- Formats in preference order: avif, webp, jpeg, png or original. The
    -- last is the <img>'s; each before it is a <source>.
    formats JSONB NOT NULL DEFAULT '["original"]',
    fallback_width INTEGER NOT NULL,
    -- original, or an aspect ratio token such as 3:2.
    ratio VARCHAR(16) NOT NULL DEFAULT 'original',
    -- scale keeps the whole picture; crop cuts it to the ratio.
    fit VARCHAR(16) NOT NULL DEFAULT 'scale',
    created BIGINT NOT NULL DEFAULT EXTRACT(EPOCH FROM NOW())::bigint,
    changed BIGINT NOT NULL DEFAULT EXTRACT(EPOCH FROM NOW())::bigint
);
