-- Lens configurations (B478c, docs/design/display.md section 3).
--
-- One row per item type and lens a site builder has configured: the config
-- entity `lens.<item_type>.<lens>`. A type with no row for a lens draws
-- through the default the kernel generates from the type's field list, so
-- an empty table changes nothing a site shows. Expand only: nothing reads or
-- writes another table differently, and the previous release ignores this
-- one.
--
-- `config` holds `layout`, `fields` and `groups`, validated by the kernel
-- on every save. `changed` (Unix seconds) is the configuration's version.

CREATE TABLE IF NOT EXISTS lens_config (
    item_type VARCHAR(64) NOT NULL,
    lens VARCHAR(64) NOT NULL CHECK (lens ~ '^[a-z][a-z0-9_]*$'),
    config JSONB NOT NULL DEFAULT '{}'::jsonb,
    changed BIGINT NOT NULL,
    PRIMARY KEY (item_type, lens)
);
