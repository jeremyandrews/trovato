-- Where a reply to a queued message goes, when it is not the site's own
-- address (DV4): the visitor who wrote through a contact form. NULL keeps the
-- site's address as the Reply-To, as every message had before. Cleared with
-- the bodies by retention.
--
-- Compatible: a nullable column with no default is a catalogue change only,
-- and the previous release neither writes nor reads it.
ALTER TABLE mail_outbox ADD COLUMN IF NOT EXISTS reply_to TEXT;
