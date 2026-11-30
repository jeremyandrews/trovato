-- When the account's current password was set. NULL for every row that
-- exists before this migration (no backfill: nobody knows when an existing
-- password was actually chosen) and for an account with no password at all.
-- The password policy's maximum age reads this, falling back to the setting's
-- own "switched on" timestamp when it is NULL, so turning the policy on does
-- not force every existing account to change at once.
ALTER TABLE users ADD COLUMN pass_changed TIMESTAMPTZ;
