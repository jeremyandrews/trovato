-- The media item's own page: the image with its alt text in the `alt`
-- attribute only, its caption and credit under it, no field labels. A site's
-- own `full` lens for `media` is kept.
INSERT INTO lens_config (item_type, lens, config, changed)
VALUES (
    'media',
    'full',
    '{"layout":"media_top","fields":[{"field":"field_file","look":"media_figure","region":"media","label":"hidden","settings":{"alt_field":"field_alt_text","caption_field":"field_caption","credit_field":"field_credit"}}]}',
    EXTRACT(EPOCH FROM NOW())::bigint
)
ON CONFLICT DO NOTHING;
