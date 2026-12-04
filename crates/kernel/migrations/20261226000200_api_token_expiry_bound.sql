-- B419c: during a rolling upgrade the previous release still issues tokens, and
-- it inserts `expires_at = NULL` when the caller sets none. The new release
-- authenticates only a token with an expiry, so a bound is given on the way in:
-- a token inserted without one expires a year from the insert, as a token
-- issued by the new release at the longest allowed lifetime does. Expand only;
-- the new release always sets its own value, which the trigger leaves alone.
CREATE OR REPLACE FUNCTION api_tokens_default_expiry() RETURNS trigger AS $$
BEGIN
    IF NEW.expires_at IS NULL THEN
        NEW.expires_at := NOW() + INTERVAL '1 year';
    END IF;
    RETURN NEW;
END;
$$ LANGUAGE plpgsql;

DROP TRIGGER IF EXISTS api_tokens_default_expiry ON api_tokens;
CREATE TRIGGER api_tokens_default_expiry
    BEFORE INSERT ON api_tokens
    FOR EACH ROW EXECUTE FUNCTION api_tokens_default_expiry();
