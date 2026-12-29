-- One row for each completed migration run (crates/kernel/src/release.rs).
-- The newest row is the release the schema belongs to.
CREATE TABLE trovato_release (
    id BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    version TEXT NOT NULL,
    applied_at BIGINT NOT NULL,
    rollback_floor BOOLEAN NOT NULL
);
