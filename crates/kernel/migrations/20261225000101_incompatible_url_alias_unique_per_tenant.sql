-- Hosted tenancy part 3: an alias is unique per blog, not across the install.
-- Two blogs may each own `/about`. Every row already stored is unique under the
-- narrower key, so it is unique under this wider one.
--
-- trovato:contract 0.105.0: the old key `(alias, language, stage_id)` is no longer read or named by this tree (config import and the media and blog plugin seeds now name the tenant too); the previous release's config import still names it as an `ON CONFLICT` arbiter and fails on aliases until it is rolled forward
CREATE UNIQUE INDEX IF NOT EXISTS uq_url_alias_tenant_alias_lang_stage
    ON url_alias (tenant_id, alias, language, stage_id);
DROP INDEX IF EXISTS uq_url_alias_alias_lang_stage;
