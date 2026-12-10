-- Hosted tenancy part 10: plugins per blog.
--
-- The plugins an install has (`plugin_status`) are the network's catalogue:
-- installed, upgraded and removed by the operator, and enabled or disabled
-- network wide as before. In `host` mode each blog then runs a catalogue
-- plugin or not, by the plugin's policy:
--
-- - `required`: on for every blog, which no blog can switch off. A plugin
--   with no row here is `required`, so every existing plugin, and every plugin
--   installed later until the operator says otherwise, runs on every blog
--   exactly as it did before this migration.
-- - `blog_choice`: off on a blog until the blog enables it (`plugin_tenant`).
-- - `network_only`: never runs on a blog's own host, and no blog is offered it.
-- - `operator_assigned`: runs on the blogs the operator enabled it for
--   (`plugin_tenant`), and no blog's own roles see, enable or disable it.
--
-- Both tables are new, so no reader of `plugin_status` changes, and the
-- previous release never reads them. A single site install never reads them.
CREATE TABLE plugin_blog_policy (
    plugin VARCHAR(64) PRIMARY KEY,
    policy VARCHAR(32) NOT NULL
        CHECK (policy IN ('blog_choice', 'required', 'network_only', 'operator_assigned')),
    updated_at BIGINT NOT NULL
);

-- Whether a plugin runs on one blog, for the `blog_choice` and
-- `operator_assigned` policies. A disabled row is kept (not deleted) so the
-- choice is visible; deleting a blog deletes its rows. The plugin's own data
-- on the blog is never touched by a change here. `set_by` says whose choice
-- the row is: an `operator_assigned` plugin runs only where the operator put
-- it, so a row a blog's own role stored while the plugin was `blog_choice`
-- does not carry over when the operator changes the policy.
CREATE TABLE plugin_tenant (
    plugin VARCHAR(64) NOT NULL,
    tenant_id UUID NOT NULL REFERENCES tenant(id) ON DELETE CASCADE,
    enabled BOOLEAN NOT NULL,
    set_by VARCHAR(16) NOT NULL CHECK (set_by IN ('operator', 'blog')),
    updated_at BIGINT NOT NULL,
    PRIMARY KEY (plugin, tenant_id)
);

CREATE INDEX plugin_tenant_tenant ON plugin_tenant (tenant_id);

-- Every existing blog's owner role may enable and disable the catalogue
-- plugins offered to the blog (part 8 seeds new blogs the same way).
INSERT INTO role_permissions (role_id, permission)
SELECT r.id, 'administer blog plugins'
FROM roles r
WHERE r.tenant_id IS NOT NULL AND r.local_name = 'owner'
ON CONFLICT DO NOTHING;
