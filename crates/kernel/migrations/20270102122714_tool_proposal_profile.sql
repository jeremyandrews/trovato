-- The profile a proposal is about (BG11 part 14), itself or by a translation of it.
--
-- What it would write is for the person and who administers accounts, so others who
-- review proposals are not shown it, and it goes when the profile does: with the
-- account. Empty for every other proposal.
--
-- The profiles are new, so nothing is known of how many there are: without ANALYZE the
-- update below may compare each proposal with each of them, with both tables held.
--
-- An autovacuum of `item` is likely now, as every account was just given a row there.
-- PostgreSQL ends one that is in the way after a second (`deadlock_timeout`), which is
-- when `trovato migrate` gives up a wait. So this one statement, whose wait holds up no
-- reader or writer, waits three; what follows it waits as the runner says.
DO $$
DECLARE
    own TEXT := current_setting('lock_timeout');
BEGIN
    IF own::interval > '0' AND own::interval < '3s' THEN
        PERFORM set_config('lock_timeout', '3s', true);
    END IF;
    ANALYZE item;
    PERFORM set_config('lock_timeout', own, true);
END $$;

ALTER TABLE tool_proposal
    ADD COLUMN profile_id UUID REFERENCES item (id) ON DELETE CASCADE;

-- Filled in here and not by the kernel: a server of the build before this one stores
-- proposals too while the new one is rolled out.
CREATE FUNCTION tool_proposal_names_profile() RETURNS trigger LANGUAGE plpgsql
SET search_path FROM CURRENT AS $$
BEGIN
    IF NEW.input ->> 'id' ~* '^[0-9a-f]{8}(-[0-9a-f]{4}){3}-[0-9a-f]{12}$' THEN
        NEW.profile_id := (
            SELECT p.id FROM item i JOIN item p ON p.id IN (i.id, i.host_id) AND p.kind = 4
            WHERE i.id = (NEW.input ->> 'id')::uuid AND i.kind IN (4, 8));
    END IF;
    RETURN NEW;
END $$;

CREATE TRIGGER tool_proposal_names_profile BEFORE INSERT ON tool_proposal
    FOR EACH ROW EXECUTE FUNCTION tool_proposal_names_profile();

-- And those it stored since the accounts got their profiles.
UPDATE tool_proposal t SET profile_id = p.id
FROM item i JOIN item p ON p.id IN (i.id, i.host_id) AND p.kind = 4
WHERE i.kind IN (4, 8)
  AND i.id = CASE
      WHEN t.input ->> 'id' ~* '^[0-9a-f]{8}(-[0-9a-f]{4}){3}-[0-9a-f]{12}$'
      THEN (t.input ->> 'id')::uuid END;
