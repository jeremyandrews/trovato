-- Keep the original object's path private until storage confirms deletion.
CREATE TABLE pending_file_erasure (
    uri TEXT PRIMARY KEY,
    next_attempt TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX pending_file_erasure_next ON pending_file_erasure (next_attempt, uri);
CREATE INDEX pending_file_erasure_lower_uri ON pending_file_erasure (lower(uri));

-- A placeholder retains its publication state and place in the reply tree.
ALTER TABLE comment ADD COLUMN tombstone BOOLEAN NOT NULL DEFAULT false;

-- The kernel creates the site key on first use, shared across processes.
CREATE TABLE account_audit_key (
    singleton BOOLEAN PRIMARY KEY CHECK (singleton),
    secret BYTEA NOT NULL CHECK (octet_length(secret) = 32)
);
