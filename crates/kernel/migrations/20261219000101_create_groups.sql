-- Groups (B298a): group types, membership and grouped content.
-- Forward-only, additive migration; no rollback.
--
-- A group type is config (`group_type`, its settings in `config`). A group is
-- an item whose type is a group type, so it keeps fields, revisions, aliases,
-- search and templates. Membership and grouped content live in one table,
-- `group_relationship`: a member is `kind = 'member'` with a user target, a
-- grouped item is `kind = 'content'` with an item target. Individual group
-- roles hang off a membership in `group_membership_role`. `group_stats` holds
-- the counts the group service keeps in the same transaction as every change.
--
-- Not to be confused with `item.item_group_id`, the stage copy link.

CREATE TABLE group_type (
    machine_name VARCHAR(64) PRIMARY KEY,
    label VARCHAR(255) NOT NULL,
    -- Visibility, join policy, creator membership, content types with their
    -- cardinality, member limit, path key, governed operations and roles.
    config JSONB NOT NULL DEFAULT '{}'::jsonb,
    created BIGINT NOT NULL,
    changed BIGINT NOT NULL
);

CREATE TABLE group_relationship (
    id UUID PRIMARY KEY,
    -- The group item. Deleting it deletes every relationship it holds.
    group_id UUID NOT NULL REFERENCES item(id) ON DELETE CASCADE,
    kind VARCHAR(16) NOT NULL,
    target_type VARCHAR(16) NOT NULL,
    -- A user id for a membership, an item id for grouped content. No foreign
    -- key, the target is one of two tables; the triggers below remove a
    -- relationship whose target is deleted.
    target_id UUID NOT NULL,
    -- Who made the relationship, when known.
    owner_id UUID,
    state VARCHAR(16) NOT NULL DEFAULT 'active',
    created BIGINT NOT NULL,
    data JSONB NOT NULL DEFAULT '{}'::jsonb,
    CONSTRAINT group_relationship_kind CHECK (
        (kind = 'member' AND target_type = 'user')
        OR (kind = 'content' AND target_type = 'item')
    ),
    CONSTRAINT group_relationship_state CHECK (state IN ('active', 'pending', 'invited')),
    CONSTRAINT group_relationship_unique UNIQUE (group_id, kind, target_type, target_id)
);

-- "Which groups is this item (or user) in": the access rule's lookup.
CREATE INDEX idx_group_relationship_target
    ON group_relationship (target_type, target_id, kind);
-- A group's newest members or content.
CREATE INDEX idx_group_relationship_group_kind_created
    ON group_relationship (group_id, kind, created DESC);
-- A user's memberships, and the membership join of the access predicate.
CREATE INDEX idx_group_relationship_member
    ON group_relationship (kind, target_id, group_id) WHERE kind = 'member';

CREATE TABLE group_membership_role (
    relationship_id UUID NOT NULL REFERENCES group_relationship(id) ON DELETE CASCADE,
    role VARCHAR(64) NOT NULL,
    PRIMARY KEY (relationship_id, role)
);

CREATE TABLE group_stats (
    group_id UUID PRIMARY KEY REFERENCES item(id) ON DELETE CASCADE,
    member_count INTEGER NOT NULL DEFAULT 0,
    content_count INTEGER NOT NULL DEFAULT 0,
    last_activity BIGINT NOT NULL
);

-- A deleted item leaves the groups it was in, in the same transaction, and
-- their counts follow.
CREATE FUNCTION group_relationship_item_deleted() RETURNS trigger AS $$
BEGIN
    WITH gone AS (
        DELETE FROM group_relationship
        WHERE target_type = 'item' AND target_id = OLD.id AND kind = 'content'
        RETURNING group_id
    )
    UPDATE group_stats s
    SET content_count = GREATEST(s.content_count - 1, 0),
        last_activity = EXTRACT(EPOCH FROM now())::BIGINT
    FROM gone
    WHERE s.group_id = gone.group_id;
    RETURN OLD;
END;
$$ LANGUAGE plpgsql;

CREATE TRIGGER group_relationship_item_deleted
    AFTER DELETE ON item
    FOR EACH ROW EXECUTE FUNCTION group_relationship_item_deleted();

-- A deleted user leaves every group, the same way.
CREATE FUNCTION group_relationship_user_deleted() RETURNS trigger AS $$
BEGIN
    WITH gone AS (
        DELETE FROM group_relationship
        WHERE target_type = 'user' AND target_id = OLD.id AND kind = 'member'
        RETURNING group_id, state
    )
    UPDATE group_stats s
    SET member_count = GREATEST(s.member_count - 1, 0),
        last_activity = EXTRACT(EPOCH FROM now())::BIGINT
    FROM gone
    WHERE s.group_id = gone.group_id AND gone.state = 'active';
    RETURN OLD;
END;
$$ LANGUAGE plpgsql;

CREATE TRIGGER group_relationship_user_deleted
    AFTER DELETE ON users
    FOR EACH ROW EXECUTE FUNCTION group_relationship_user_deleted();

-- `bypass group access` skips group rules. A site administrator (the
-- `users.is_admin` column) holds it implicitly; a role that administers the
-- site gets it here, so no site administrator loses sight of grouped content.
INSERT INTO role_permissions (role_id, permission)
SELECT DISTINCT role_id, 'bypass group access'
FROM role_permissions
WHERE permission = 'administer site'
ON CONFLICT DO NOTHING;
