-- B292: fields on accounts, and profile types.
--
-- Account fields reuse the item field system (FieldDefinition/FieldType):
-- the same field types, cardinality, widgets, validation and storage
-- approach as item fields, so a site does not need a second field system.
--
-- `account_field_settings` is a singleton row (there is exactly one set of
-- account fields, attached directly to every account) shaped like
-- `item_type.settings`: a `{"fields": [...]}` object, merged in place the
-- same way `item_type.settings` is (see `content::account_field`). The
-- values an account's fields hold live in the existing `users.data` column,
-- under a `fields` key, beside `pending_email` and the other ad hoc keys
-- already stored there — no new column on `users`, so no rewrite of that
-- table and no migration an existing account notices.
CREATE TABLE account_field_settings (
    id SMALLINT PRIMARY KEY DEFAULT 1 CHECK (id = 1),
    settings JSONB NOT NULL DEFAULT '{}'::jsonb,
    created TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    changed TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

INSERT INTO account_field_settings (id, settings) VALUES (1, '{"fields": []}'::jsonb);

-- A profile type is a named field bundle an account may carry one of, at
-- most, per type ("member", "author", ...): its own tab on the profile edit
-- page, its own fields, and type level settings (shown at registration,
-- required, which roles get it) under `settings` the same way `item_type`
-- carries its field list.
CREATE TABLE profile_type (
    type_name VARCHAR(64) PRIMARY KEY CHECK (type_name ~ '^[a-z][a-z0-9_]*$'),
    label VARCHAR(255) NOT NULL,
    description TEXT NOT NULL DEFAULT '',
    settings JSONB NOT NULL DEFAULT '{}'::jsonb,
    created TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    changed TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

-- One profile of a type per account: an admin dropping the "member" type's
-- required flag does not retroactively create or delete rows, so this is
-- "at most one", enforced here, rather than "exactly one".
CREATE TABLE user_profile (
    id UUID PRIMARY KEY,
    user_id UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    profile_type VARCHAR(64) NOT NULL REFERENCES profile_type(type_name) ON DELETE CASCADE,
    fields JSONB NOT NULL DEFAULT '{}'::jsonb,
    created TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    changed TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    UNIQUE (user_id, profile_type)
);

CREATE INDEX idx_user_profile_user ON user_profile (user_id);
CREATE INDEX idx_user_profile_type ON user_profile (profile_type);
