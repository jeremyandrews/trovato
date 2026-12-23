-- Seed the core image sets (docs/design/display.md, section 5): `card` for
-- grid and carousel cells, `hero` for the hero lens, `thumbnail` for small
-- pictures beside a title, and `content`, which a lens or look naming a set
-- that does not exist draws with. AVIF first, then the original's own format.
-- Forward-only migration; no rollback.

INSERT INTO image_set (id, name, label, widths, formats, fallback_width, ratio, fit, created, changed) VALUES
(gen_random_uuid(), 'card', 'Card', '[400, 800, 1200]'::jsonb, '["avif", "original"]'::jsonb, 800, '3:2', 'crop', EXTRACT(EPOCH FROM NOW())::bigint, EXTRACT(EPOCH FROM NOW())::bigint),
(gen_random_uuid(), 'hero', 'Hero', '[960, 1600, 2400]'::jsonb, '["avif", "original"]'::jsonb, 1600, 'original', 'scale', EXTRACT(EPOCH FROM NOW())::bigint, EXTRACT(EPOCH FROM NOW())::bigint),
(gen_random_uuid(), 'thumbnail', 'Thumbnail', '[160, 320]'::jsonb, '["avif", "original"]'::jsonb, 160, '1:1', 'crop', EXTRACT(EPOCH FROM NOW())::bigint, EXTRACT(EPOCH FROM NOW())::bigint),
(gen_random_uuid(), 'content', 'Content', '[480, 800, 1200, 1600]'::jsonb, '["avif", "original"]'::jsonb, 800, 'original', 'scale', EXTRACT(EPOCH FROM NOW())::bigint, EXTRACT(EPOCH FROM NOW())::bigint)
ON CONFLICT (name) DO NOTHING;
