-- Whether an account that holds the role must have a second factor (B353): a
-- confirmed authenticator app or a passkey. Read at sign in.
--
-- Expand step: the column has a default, so the previous release inserts and
-- updates roles without naming it and keeps working. The kernel refuses it on
-- the `anonymous` roles, which nobody signs in as.
ALTER TABLE roles
    ADD COLUMN IF NOT EXISTS requires_second_factor BOOLEAN NOT NULL DEFAULT FALSE;
