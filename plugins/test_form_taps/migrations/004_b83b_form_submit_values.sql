-- The values each recorded tap_form_submit carried, as JSON, so a test can
-- check what a plugin is told about a submission, not only that it was told.
ALTER TABLE b83b_form_submits ADD COLUMN IF NOT EXISTS submitted_values TEXT NOT NULL DEFAULT '{}';
