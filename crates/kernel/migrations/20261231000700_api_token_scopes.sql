-- B419c: an API token carries a grant: scopes, an optional tool allowlist and
-- the `apply` bit. Expand only: the columns have defaults, so the previous
-- release, which neither reads nor writes them, keeps working.
ALTER TABLE api_tokens
    ADD COLUMN scopes TEXT[] NOT NULL DEFAULT ARRAY['content:read'],
    ADD COLUMN tools TEXT[] NOT NULL DEFAULT '{}',
    ADD COLUMN apply BOOLEAN NOT NULL DEFAULT FALSE;

-- Every existing token becomes a `content:read` token (the column default)
-- that expires within a year of this migration, sooner when it already did.
UPDATE api_tokens
   SET expires_at = LEAST(COALESCE(expires_at, NOW() + INTERVAL '1 year'),
                          NOW() + INTERVAL '1 year');
