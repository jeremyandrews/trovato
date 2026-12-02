A group member must be an existing user. `GroupService::add_member` accepted
any id but the anonymous one, and because `group_relationship.target_id` is
polymorphic it has no foreign key, so a membership for an id with no `users`
row was written, counted toward `max_members`, and could never be removed by
the trigger that clears a deleted user's memberships. Writing a membership now
reads the user's row `FOR KEY SHARE` in the same transaction, the read that
already held it against deletion, and refuses the membership when there is no
row. The agreement test's matrix cleanup now reports every deletion that fails
and checks that none of the rows the matrix created survive it.
