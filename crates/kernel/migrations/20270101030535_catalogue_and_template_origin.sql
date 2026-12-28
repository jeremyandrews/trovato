-- BG57s4 (hosted tenancy part S4): what the code ships, and where a site's
-- copy of a template came from.
--
-- `catalogue_definition` is the operator's: one row for each definition the
-- kernel or a plugin ships (an item type, a gather, a text format), with its
-- owner (`kernel` or the plugin's name) and the SHA-256 of its canonical JSON
-- as the code shipped it. The hashes come with the code
-- (`crates/kernel/catalogue/<owner>.tsv`) and every start writes them here,
-- so a stored definition whose hash differs is one an operator edited.
--
-- `template_origin` is a site's: one row for each definition the site holds
-- as a copy of a network template (only roles so far), naming the template's
-- kind and id and its hash when it was copied. Deleting the site deletes its
-- rows, and deleting the site's copy of a role deletes that role's row.
--
-- Expand only: two new tables the previous release never reads.

CREATE TABLE IF NOT EXISTS catalogue_definition (
    kind VARCHAR(32) NOT NULL CHECK (kind ~ '^[a-z][a-z_]*$'),
    id VARCHAR(255) NOT NULL,
    owner VARCHAR(64) NOT NULL,
    sha256 CHAR(64) NOT NULL CHECK (sha256 ~ '^[0-9a-f]{64}$'),
    -- Unix seconds: when a start last wrote this hash.
    recorded BIGINT NOT NULL,
    PRIMARY KEY (kind, id)
);

CREATE TABLE IF NOT EXISTS template_origin (
    tenant_id UUID NOT NULL REFERENCES tenant(id) ON DELETE CASCADE,
    kind VARCHAR(32) NOT NULL CHECK (kind ~ '^[a-z][a-z_]*$'),
    -- The template's id on the network: a role's machine name.
    template_id VARCHAR(255) NOT NULL,
    template_sha256 CHAR(64) NOT NULL CHECK (template_sha256 ~ '^[0-9a-f]{64}$'),
    -- The site's copy, for a role.
    role_id UUID NULL REFERENCES roles(id) ON DELETE CASCADE,
    -- Unix seconds: when the copy was made or last replaced.
    copied BIGINT NOT NULL,
    PRIMARY KEY (tenant_id, kind, template_id),
    CHECK (kind <> 'role' OR role_id IS NOT NULL)
);

CREATE INDEX IF NOT EXISTS template_origin_role_id ON template_origin (role_id)
    WHERE role_id IS NOT NULL;
