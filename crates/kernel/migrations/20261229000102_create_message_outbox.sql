-- B318: queued text messages (the `message.send` provider slot,
-- docs/design/slots.md). Every message is a row here, written by
-- `MessageService` and nothing else, and ends sent, failed or cancelled. Modelled
-- on `mail_outbox`. Expand only: one new table, nothing an older release reads.

CREATE TABLE message_outbox (
    id BIGSERIAL PRIMARY KEY,
    tenant_id UUID NOT NULL REFERENCES tenant(id) ON DELETE CASCADE,
    -- E.164, the form every send goes out in.
    recipient TEXT NOT NULL,
    -- Plain text, at most 1600 characters. Cleared by retention once the
    -- message is finished and old enough.
    body TEXT,
    -- The operator's sender id (`MESSAGE_SENDER`) at queue time, if any.
    sender TEXT,
    -- Who asked: `cli`, or `plugin:<machine name>`.
    origin TEXT NOT NULL,
    status TEXT NOT NULL DEFAULT 'queued'
        CHECK (status IN ('queued', 'sending', 'sent', 'failed', 'cancelled')),
    attempts INTEGER NOT NULL DEFAULT 0,
    max_attempts INTEGER NOT NULL DEFAULT 12,
    next_attempt_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    locked_until TIMESTAMPTZ,
    locked_by TEXT,
    last_error TEXT,
    -- The provider that accepted the message: `plugin:<machine name>` or
    -- `builtin`. Null until a send is accepted.
    sent_via TEXT,
    -- The provider's own id for the accepted message.
    provider_reference TEXT,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    sent_at TIMESTAMPTZ,
    finished_at TIMESTAMPTZ,
    body_purged_at TIMESTAMPTZ
);

CREATE INDEX message_outbox_due
    ON message_outbox (next_attempt_at, id) WHERE status IN ('queued', 'sending');

-- The two caps count rows by blog and age, and by recipient and age.
CREATE INDEX message_outbox_tenant_created ON message_outbox (tenant_id, created_at);
CREATE INDEX message_outbox_recipient_created
    ON message_outbox (tenant_id, recipient, created_at);

-- Retention finds finished rows by age: one index per query, so a pass with
-- nothing eligible reads the index, not the table.
CREATE INDEX message_outbox_finished ON message_outbox (finished_at)
    WHERE finished_at IS NOT NULL;
CREATE INDEX message_outbox_body_unpurged ON message_outbox (finished_at)
    WHERE finished_at IS NOT NULL AND body_purged_at IS NULL;
