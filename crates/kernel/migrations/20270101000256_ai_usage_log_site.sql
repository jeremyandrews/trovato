-- B607: which site an AI call was made for, so each site sees and is held to
-- its own use alone.
--
-- All of it happens only where the column is missing: running this again must
-- not take away what a site's owner has granted since.
DO $$
BEGIN
    IF EXISTS (
        SELECT 1 FROM information_schema.columns
        WHERE table_schema = current_schema()
          AND table_name = 'ai_usage_log'
          AND column_name = 'tenant_id'
    ) THEN
        RETURN;
    END IF;

    -- The default tenant is the network and every standalone site. The column
    -- has it as its default, so the previous release keeps writing rows on this
    -- schema.
    ALTER TABLE ai_usage_log
        ADD COLUMN tenant_id UUID NOT NULL
            DEFAULT '0193a5a0-0001-7000-8000-000000000001'
            REFERENCES tenant(id) ON DELETE CASCADE;

    -- A call recorded before now names its site only through the person it was
    -- made for: an account belongs to one site. A visitor's, a plugin's
    -- background work and the kernel's own say nothing of where they ran, and
    -- stay the network's, whose provider they were all sent to.
    UPDATE ai_usage_log l
    SET tenant_id = u.tenant_id
    FROM users u
    WHERE u.id = l.user_id
      AND u.id <> '00000000-0000-0000-0000-000000000000'
      AND u.tenant_id <> l.tenant_id;

    CREATE INDEX idx_ai_usage_log_site ON ai_usage_log (tenant_id, created);

    -- A site's roles may hold these from this release on, when the site's owner
    -- gives them. Until now no site role could: a row saying so granted
    -- nothing, so none may start to grant something by itself.
    DELETE FROM role_permissions rp
    USING roles r
    WHERE r.id = rp.role_id
      AND r.tenant_id IS NOT NULL
      AND r.tenant_id <> '0193a5a0-0001-7000-8000-000000000001'
      AND rp.permission IN ('use ai', 'configure ai', 'view ai usage');
END
$$;
