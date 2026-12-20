-- Provider events received at /_in/{endpoint} (docs/design/inbound-events.md).
-- New tables only, so the previous release runs unchanged beside them.

CREATE TABLE inbound_endpoint (
    id TEXT PRIMARY KEY,
    plugin_name VARCHAR(64) NOT NULL,
    scheme TEXT NOT NULL,
    options JSONB NOT NULL DEFAULT '{}',
    keep_headers TEXT[] NOT NULL DEFAULT '{}',
    enabled BOOLEAN NOT NULL DEFAULT true,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    -- Either every event goes to one tenant, or rules choose it, never both.
    tenant_id UUID REFERENCES tenant(id) ON DELETE CASCADE,
    rules JSONB,
    CONSTRAINT inbound_endpoint_routing CHECK ((tenant_id IS NULL) <> (rules IS NULL))
);

CREATE TABLE inbound_event (
    id BIGSERIAL PRIMARY KEY,
    endpoint_id TEXT NOT NULL REFERENCES inbound_endpoint(id) ON DELETE CASCADE,
    external_id TEXT NOT NULL,
    state TEXT NOT NULL CHECK (state IN ('queued', 'unrouted', 'done', 'dead')),
    tenant_id UUID REFERENCES tenant(id) ON DELETE CASCADE,
    routed_by JSONB,
    received_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    headers JSONB NOT NULL DEFAULT '{}',
    body BYTEA NOT NULL,
    detail JSONB NOT NULL DEFAULT '{}',
    -- The plugin_queue row delivering the event, while it exists.
    job_id BIGINT,
    UNIQUE (endpoint_id, external_id)
);

-- The queued cap count and the later sweep for queued events with no job.
CREATE INDEX inbound_event_queued ON inbound_event (endpoint_id, id) WHERE state = 'queued';

-- What the owning plugin maintains: a provider's account or reference to a tenant.
CREATE TABLE inbound_route (
    endpoint_id TEXT NOT NULL REFERENCES inbound_endpoint(id) ON DELETE CASCADE,
    route_value TEXT NOT NULL,
    tenant_id UUID NOT NULL REFERENCES tenant(id) ON DELETE CASCADE,
    PRIMARY KEY (endpoint_id, route_value)
);
CREATE INDEX inbound_route_tenant ON inbound_route (tenant_id);
CREATE INDEX inbound_event_tenant ON inbound_event (tenant_id) WHERE tenant_id IS NOT NULL;
