-- Provider slots (B315): which mail transport accepted a message. `builtin` for
-- the kernel's own SMTP, `plugin:<machine name>` for a plugin chosen for the
-- `mail.transport` slot. Null until a send is accepted, and on rows sent before
-- this column existed. Additive: the previous release neither reads nor writes
-- it.
ALTER TABLE mail_outbox ADD COLUMN IF NOT EXISTS sent_via TEXT;
