-- The `markdown` text format (B297c).
--
-- A format whose filter is `markdown` is rendered by the kernel's one Markdown
-- renderer and cleaned by its Markdown sanitizer. The `filter` column accepts
-- the new value, the format is seeded, and every role that may use
-- `filtered_html` may use it too, so an editor who could write rich text
-- yesterday can write Markdown today. Nothing existing changes. A release
-- that does not know the filter skips the row, so the previous release keeps
-- working on this schema (expand now, contract later).
--
-- `ON CONFLICT DO NOTHING`: a site that already made a format named
-- `markdown` keeps it as it is, and no role is granted anything for it.
--
-- trovato:contract 0.106.0: the filter check is replaced by a wider one; every value the previous release writes (escape, html, none) still passes it, and no ON CONFLICT names the constraint

ALTER TABLE text_format DROP CONSTRAINT IF EXISTS text_format_filter_check;
ALTER TABLE text_format
    ADD CONSTRAINT text_format_filter_check
    CHECK (filter IN ('escape', 'html', 'none', 'markdown'));

INSERT INTO text_format
    (format, name, weight, filter, allowed_tags, allowed_attributes,
     convert_newlines, convert_urls, created, changed)
VALUES
    ('markdown', 'Markdown', 3, 'markdown', '[]'::jsonb, '{}'::jsonb,
     FALSE, FALSE,
     EXTRACT(EPOCH FROM NOW())::BIGINT, EXTRACT(EPOCH FROM NOW())::BIGINT)
ON CONFLICT (format) DO NOTHING;

INSERT INTO role_permissions (role_id, permission)
SELECT DISTINCT role_id, 'use markdown'
FROM role_permissions
WHERE permission = 'use filtered_html'
  AND EXISTS (SELECT 1 FROM text_format WHERE format = 'markdown' AND filter = 'markdown')
ON CONFLICT DO NOTHING;
