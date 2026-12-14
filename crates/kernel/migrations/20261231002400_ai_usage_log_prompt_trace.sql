-- Which prompt produced an AI answer (B407b).
--
-- `prompt_hash` is the SHA 256 of the system message a chatbot or Assistant
-- call sent, as lowercase hex; `profile_surface` is the AI profile surface
-- that call resolved (`chatbot`, `assistant`, `assistant:<scope>`). The
-- prompt text itself is never stored. Both are nullable and nothing reads
-- them but the usage page, so the previous release keeps working on this
-- schema (expand only).
ALTER TABLE ai_usage_log
    ADD COLUMN IF NOT EXISTS prompt_hash TEXT,
    ADD COLUMN IF NOT EXISTS profile_surface TEXT;

-- The usage page lists the latest traced calls; this keeps that read to the
-- traced rows however long the untraced history grows.
CREATE INDEX IF NOT EXISTS idx_ai_usage_log_traced
    ON ai_usage_log (created DESC)
    WHERE prompt_hash IS NOT NULL;
