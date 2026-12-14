-- B430: each publish record keeps what the review showed, as groups of
-- entries (`StageReview::groups`), so its result page lists every entry the
-- publish wrote, skipped or held back, whatever kind it was. Expand only: a
-- release that does not write it leaves the default.
ALTER TABLE stage_publish ADD COLUMN IF NOT EXISTS groups JSONB NOT NULL DEFAULT '[]'::jsonb;
