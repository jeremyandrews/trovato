-- Hosted tenancy part 3: an alias is unique per blog, not across the install.
-- Two blogs may each own `/about`. Existing rows all carry the default tenant
-- (or their own blog's id), so the wider key admits every row already there.
CREATE UNIQUE INDEX IF NOT EXISTS uq_url_alias_tenant_alias_lang_stage
    ON url_alias (tenant_id, alias, language, stage_id);
DROP INDEX IF EXISTS uq_url_alias_alias_lang_stage;
