-- The profile a proposal is about (BG11 part 14), itself or by a translation of it.
--
-- What it would write is for the person and who administers accounts, so others who
-- review proposals are not shown it, and it goes when the profile does: with the
-- account. Empty for every other proposal, and for those there are: no release
-- before this one has profiles.
ALTER TABLE tool_proposal
    ADD COLUMN profile_id UUID REFERENCES item (id) ON DELETE CASCADE;

-- Filled in here and not by the kernel: a server of the build before this one stores
-- proposals too while the new one is rolled out.
CREATE FUNCTION tool_proposal_names_profile() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF NEW.input ->> 'id' ~* '^[0-9a-f]{8}(-[0-9a-f]{4}){3}-[0-9a-f]{12}$' THEN
        NEW.profile_id := (
            SELECT p.id FROM item i JOIN item p ON p.id IN (i.id, i.host_id) AND p.kind = 4
            WHERE i.id = (NEW.input ->> 'id')::uuid);
    END IF;
    RETURN NEW;
END $$;

CREATE TRIGGER tool_proposal_names_profile BEFORE INSERT ON tool_proposal
    FOR EACH ROW EXECUTE FUNCTION tool_proposal_names_profile();
