-- Whether an enabled plugin implements `tap_field_access`, as its manifest
-- said the last time a server loaded it. NULL: no server has loaded it since
-- this column was added.
--
-- A plugin that did not load casts no vote, and only its files say whether it
-- guards fields. When those are gone or unreadable this answers instead, and a
-- plugin nobody has an answer for is treated as one that does
-- (`crates/kernel/src/plugin/field_guards.rs`). The previous release neither
-- reads nor writes the column.
ALTER TABLE plugin_status ADD COLUMN guards_fields BOOLEAN;

-- One row while the static search index lacks the fields of a page because a
-- plugin that guards them did not load or did not answer when the page was
-- written (`crates/kernel/src/cron/pagefind.rs`). The first index run that can
-- ask the plugin again builds the whole index and takes the row out.
CREATE TABLE search_index_incomplete (
    id            BOOLEAN     PRIMARY KEY DEFAULT true CHECK (id),
    -- While the plugin is missing: a whole build took out what the index held
    -- of any field from before.
    emptied       BOOLEAN     NOT NULL DEFAULT false,
    marked_at     TIMESTAMPTZ NOT NULL DEFAULT clock_timestamp(),
    -- Not before: a plugin that keeps failing would have the whole index built
    -- on every run.
    rebuild_after TIMESTAMPTZ NOT NULL DEFAULT clock_timestamp()
);
