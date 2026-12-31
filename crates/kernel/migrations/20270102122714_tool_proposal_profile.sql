-- The profile a proposal is about (BG11 part 14), itself or by a translation of it.
--
-- What it would write is for the person and who administers accounts, so others who
-- review proposals are not shown it, and it goes when the profile does: with the
-- account. Empty for every other proposal, and for those there are: no release
-- before this one has profiles.
ALTER TABLE tool_proposal
    ADD COLUMN profile_id UUID REFERENCES item (id) ON DELETE CASCADE;
