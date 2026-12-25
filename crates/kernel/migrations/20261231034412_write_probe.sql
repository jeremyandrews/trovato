-- The write probe's table (`WRITE_PROBE`, crates/kernel/src/write_probe.rs):
-- each server inserts, reads and deletes one row a minute to prove it can
-- write. Empty between probes; expand only.
CREATE TABLE IF NOT EXISTS write_probe (
    id UUID PRIMARY KEY,
    written_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

COMMENT ON TABLE write_probe IS 'One row at a time per server, written, read and deleted each minute to prove the database takes writes (WRITE_PROBE)';
