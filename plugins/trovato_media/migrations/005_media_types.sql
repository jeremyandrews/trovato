-- The five default media types (BG15 part 2a): items of kind `media` whose
-- `settings.media` names their source and source field. Forward-only.
--
--   type          source       source field      metadata (system fields)
--   image         image        file (File)       width, height, mime, filesize
--   document      file         file (File)       mime, filesize
--   video         video_file   file (File)       mime, filesize
--   audio         audio_file   file (File)       mime, filesize
--   remote_video  oembed       url (Link)        provider
--
-- A metadata field is a system field (`settings.system`): never on a form,
-- written by the source on save. A site adds fields to these types in the
-- field UI, and may add media types of its own on any source.
--
-- A type of one of these names that already exists (a network type of another
-- kind, or a site's own type, which is content) is left as it is, with a
-- warning naming it: the files move (BG15f) converts it. The `media` content
-- type this plugin declares is not touched.

DO $$
DECLARE
    taken RECORD;
BEGIN
    FOR taken IN
        SELECT t.type, t.kind AS what FROM item_type t
        WHERE t.type IN ('image', 'document', 'video', 'audio', 'remote_video')
          AND t.kind <> 'media'
        UNION ALL
        SELECT DISTINCT s.type, 'a site''s own type' FROM site_item_type s
        WHERE s.type IN ('image', 'document', 'video', 'audio', 'remote_video')
    LOOP
        RAISE WARNING 'trovato_media: item type % already exists (%), so the default media type % is not installed; the files move converts it',
            taken.type, taken.what, taken.type;
    END LOOP;
END
$$;

WITH field AS (
    SELECT * FROM (VALUES
        ('file', '{"field_name": "file", "field_type": "File", "label": "File", "required": true, "cardinality": 1, "settings": {}}'::jsonb),
        ('url', '{"field_name": "url", "field_type": "Link", "label": "URL", "required": true, "cardinality": 1, "settings": {"external_only": true}}'::jsonb),
        ('alt', '{"field_name": "alt", "field_type": {"Text": {"max_length": 1024}}, "label": "Alternative text", "required": false, "cardinality": 1, "settings": {}}'::jsonb),
        ('decorative', '{"field_name": "decorative", "field_type": "Boolean", "label": "Decorative", "required": false, "cardinality": 1, "settings": {}}'::jsonb),
        ('caption', '{"field_name": "caption", "field_type": "TextLong", "label": "Caption", "required": false, "cardinality": 1, "settings": {}}'::jsonb),
        ('description', '{"field_name": "description", "field_type": "TextLong", "label": "Description", "required": false, "cardinality": 1, "settings": {}}'::jsonb),
        ('credit', '{"field_name": "credit", "field_type": {"Text": {"max_length": null}}, "label": "Credit", "required": false, "cardinality": 1, "settings": {}}'::jsonb),
        ('licence', '{"field_name": "licence", "field_type": "List", "label": "Licence", "required": false, "cardinality": 1, "settings": {"allowed_values": [{"key": "all_rights_reserved", "label": "All rights reserved"}, {"key": "cc_by", "label": "CC BY 4.0"}, {"key": "cc_by_sa", "label": "CC BY-SA 4.0"}, {"key": "cc0", "label": "CC0 (public domain)"}]}}'::jsonb),
        ('transcript', '{"field_name": "transcript", "field_type": "TextLong", "label": "Transcript", "required": false, "cardinality": 1, "settings": {}}'::jsonb),
        ('width', '{"field_name": "width", "field_type": "Integer", "label": "Width", "required": false, "cardinality": 1, "settings": {"system": true}}'::jsonb),
        ('height', '{"field_name": "height", "field_type": "Integer", "label": "Height", "required": false, "cardinality": 1, "settings": {"system": true}}'::jsonb),
        ('mime', '{"field_name": "mime", "field_type": {"Text": {"max_length": 255}}, "label": "MIME type", "required": false, "cardinality": 1, "settings": {"system": true}}'::jsonb),
        ('filesize', '{"field_name": "filesize", "field_type": "Integer", "label": "File size", "required": false, "cardinality": 1, "settings": {"system": true}}'::jsonb),
        ('provider', '{"field_name": "provider", "field_type": {"Text": {"max_length": 255}}, "label": "Provider", "required": false, "cardinality": 1, "settings": {"system": true}}'::jsonb)
    ) AS f(name, def)
),
media_type AS (
    SELECT * FROM (VALUES
        ('image', 'Image', 'An image, with its alternative text.', 'image', 'file',
         ARRAY['file', 'alt', 'decorative', 'caption', 'credit', 'licence', 'width', 'height', 'mime', 'filesize']),
        ('document', 'Document', 'A file to download: a PDF, a spreadsheet, an archive.', 'file', 'file',
         ARRAY['file', 'description', 'credit', 'licence', 'mime', 'filesize']),
        ('video', 'Video', 'A video file.', 'video_file', 'file',
         ARRAY['file', 'caption', 'credit', 'licence', 'transcript', 'mime', 'filesize']),
        ('audio', 'Audio', 'An audio file.', 'audio_file', 'file',
         ARRAY['file', 'caption', 'credit', 'licence', 'transcript', 'mime', 'filesize']),
        ('remote_video', 'Remote video', 'A video hosted elsewhere, by its address.', 'oembed', 'url',
         ARRAY['url', 'caption', 'credit', 'licence', 'provider'])
    ) AS t(type, label, description, source, source_field, fields)
)
INSERT INTO item_type (type, label, description, has_title, title_label, plugin, settings, kind)
SELECT t.type, t.label, t.description, TRUE, 'Name', 'trovato_media',
       jsonb_build_object(
           'fields', (SELECT jsonb_agg(f.def ORDER BY n.ord)
                      FROM unnest(t.fields) WITH ORDINALITY AS n(name, ord)
                      JOIN field f ON f.name = n.name),
           'media', jsonb_build_object('source', t.source, 'source_field', t.source_field)
       ),
       'media'
FROM media_type t
WHERE NOT EXISTS (SELECT 1 FROM item_type x WHERE x.type = t.type)
  AND NOT EXISTS (SELECT 1 FROM site_item_type s WHERE s.type = t.type)
ON CONFLICT (type) DO NOTHING;
