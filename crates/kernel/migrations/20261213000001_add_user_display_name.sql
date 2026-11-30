-- An optional display name, shown to readers in place of the login name
-- wherever the site names a person (item bylines, comments, feeds, "Logged
-- in as"). Empty means not set, so every existing account is unchanged.
-- The login name (`users.name`) stays the identifier everywhere else.
ALTER TABLE users ADD COLUMN display_name VARCHAR(255) NOT NULL DEFAULT '';
