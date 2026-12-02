-- A deleted user leaves every group, and each group's last activity moves
-- whatever state the membership was in, as removing it through the group
-- service does; only an active membership lowers the member count.
CREATE OR REPLACE FUNCTION group_relationship_user_deleted() RETURNS trigger AS $$
BEGIN
    WITH gone AS (
        DELETE FROM group_relationship
        WHERE target_type = 'user' AND target_id = OLD.id AND kind = 'member'
        RETURNING group_id, state
    )
    UPDATE group_stats s
    SET member_count = GREATEST(
            s.member_count - CASE WHEN gone.state = 'active' THEN 1 ELSE 0 END, 0),
        last_activity = EXTRACT(EPOCH FROM now())::BIGINT
    FROM gone
    WHERE s.group_id = gone.group_id;
    RETURN OLD;
END;
$$ LANGUAGE plpgsql;
