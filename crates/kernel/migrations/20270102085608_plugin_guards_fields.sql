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
