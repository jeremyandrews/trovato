-- BG54a fixture: a plugin table that holds one blog's rows.
--
-- Written as a plugin with no notion of blogs writes it: no `tenant_id`, and a
-- unique key on `slug` alone. The plugin declares the table in `blog_tables`,
-- so after this migration the kernel adds `tenant_id` and widens both unique
-- keys (the constraint on `slug` and the index on `lower(title)`) to lead
-- with it, which is what lets two blogs each have a note of one slug.
CREATE TABLE IF NOT EXISTS bg54_note (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    slug TEXT NOT NULL UNIQUE,
    title TEXT NOT NULL DEFAULT '',
    run TEXT NOT NULL DEFAULT '',
    hits BIGINT NOT NULL DEFAULT 0
);

CREATE UNIQUE INDEX IF NOT EXISTS bg54_note_title_uq ON bg54_note (lower(title))
    WHERE title <> '';
