-- trovato:contract 0.105.0: 0.105.0 writes only draft, published and archived and never relies on this check refusing other values
--
-- Configurable moderation workflows (B301): which states and transitions a
-- moderated type's items move through were compiled into the kernel (Draft,
-- Published, Archived) and enforced here by a CHECK constraint, so a site
-- could not add a review step. States and transitions are now one site
-- configuration variable, `moderation.workflows`
-- (`content::moderation::ModerationWorkflow`), read the way the stage
-- workflow is: on each write, never cached.
--
-- The write path only ever stores one of a workflow's own state ids, so
-- dropping the constraint changes nothing about what gets written; it only
-- stops refusing a state a site's own workflow has defined.
--
-- The variable is seeded with exactly the three states and five transitions
-- the constraint used to enforce, under the workflow id `editorial`, so an
-- existing site's moderated items keep working with no further change: the
-- permission names a role already holds (`use editorial transition publish`,
-- and so on) are exactly what the seeded workflow derives.

ALTER TABLE item_revision DROP CONSTRAINT IF EXISTS item_revision_moderation_state_check;

INSERT INTO site_config (key, value) VALUES (
    'moderation.workflows',
    '{
        "workflows": [
            {
                "id": "editorial",
                "label": "Editorial",
                "default_state": "draft",
                "states": [
                    {"id": "draft", "label": "Draft", "published": false, "default_revision": false},
                    {"id": "published", "label": "Published", "published": true, "default_revision": true},
                    {"id": "archived", "label": "Archived", "published": false, "default_revision": true}
                ],
                "transitions": [
                    {"id": "create_new_draft", "label": "Create New Draft", "from": ["draft", "published"], "to": "draft"},
                    {"id": "publish", "label": "Publish", "from": ["draft", "published"], "to": "published"},
                    {"id": "archive", "label": "Archive", "from": ["published"], "to": "archived"},
                    {"id": "archived_draft", "label": "Restore to Draft", "from": ["archived"], "to": "draft"},
                    {"id": "archived_published", "label": "Restore", "from": ["archived"], "to": "published"}
                ]
            }
        ]
    }'::jsonb
) ON CONFLICT (tenant_id, key) DO NOTHING;
