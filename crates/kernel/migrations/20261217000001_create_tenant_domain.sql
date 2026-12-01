-- Hostname-to-tenant map for host-based tenant resolution (BG4 part a).
--
-- Looked up once at startup and on a TenantDomains cache-generation bump into
-- an in-memory map (`middleware::tenant`); never queried per request. Every
-- stored hostname is already normalised (lowercase, no port, no trailing
-- dot) by the code that writes it, so the map's keys match the normalised
-- request `Host` byte-for-byte.
CREATE TABLE IF NOT EXISTS tenant_domain (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    tenant_id UUID NOT NULL REFERENCES tenant(id) ON DELETE CASCADE,
    hostname VARCHAR(255) NOT NULL UNIQUE,
    is_primary BOOLEAN NOT NULL DEFAULT FALSE,
    created BIGINT NOT NULL DEFAULT EXTRACT(EPOCH FROM NOW())::BIGINT
);

CREATE INDEX IF NOT EXISTS idx_tenant_domain_tenant_id ON tenant_domain(tenant_id);

-- At most one primary domain per tenant (the one `SITE_URL` is derived from).
CREATE UNIQUE INDEX IF NOT EXISTS uq_tenant_domain_primary
    ON tenant_domain(tenant_id) WHERE is_primary;
