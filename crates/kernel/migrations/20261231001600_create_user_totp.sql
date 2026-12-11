-- TOTP enrolment and recovery codes (B350). `secret` is never the plain TOTP
-- secret: it is sealed under `crate::secret_box::SecretBox` with the owning
-- user's id as associated data. A row with `confirmed_at` NULL is an
-- in-progress enrolment and never counts as an active second factor; a wrong
-- confirmation code leaves it exactly as it is rather than storing anything.
CREATE TABLE user_totp (
    user_id UUID PRIMARY KEY REFERENCES users(id) ON DELETE CASCADE,
    secret BYTEA NOT NULL,
    confirmed_at TIMESTAMPTZ,
    last_used_step BIGINT NOT NULL DEFAULT 0,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

-- One row per issued recovery code. `code_hash` is HMAC-SHA256 under a
-- second `SecretBox`-derived key, never the code itself; `used_at` set marks
-- it spent, so a code is usable exactly once.
CREATE TABLE user_recovery_codes (
    id UUID PRIMARY KEY,
    user_id UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    code_hash BYTEA NOT NULL,
    used_at TIMESTAMPTZ
);

CREATE INDEX idx_user_recovery_codes_user_id ON user_recovery_codes(user_id);
