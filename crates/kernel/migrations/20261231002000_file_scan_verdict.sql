-- B321a: how each stored file was scanned (the `file.scan` slot). Both columns
-- are nullable: a file stored before the slot existed was not scanned, and says
-- so by having neither. Forward only; nothing reads them but the admin's eyes.
ALTER TABLE file_managed ADD COLUMN IF NOT EXISTS scan_verdict TEXT;
ALTER TABLE file_managed ADD COLUMN IF NOT EXISTS scan_provider TEXT;
