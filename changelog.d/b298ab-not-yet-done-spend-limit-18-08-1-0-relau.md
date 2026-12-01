Groups, part one ([#414](https://github.com/jeremyandrews/trovato/pull/414)). A
group type is config: visibility (public or private), a join policy stored for
the flows to come, creator membership, the item types its groups may hold with
how many groups one item may be in, a member limit, a path key, the operations
its rules govern, and its roles. A group is an item of that type, so it keeps
fields, revisions, aliases, search and templates. Membership and grouped
content are rows of one table, `group_relationship`, with individual roles in
`group_membership_role` and the counts in `group_stats`, written in the same
transaction as every change. Adding an item to a group or taking it out never
re-saves it.

Group roles come in three scopes: outsider and insider roles are mapped from
site roles, individual roles are assigned to one member in one group. Once an
item is in a group whose type governs an operation, group permissions decide
it and site permissions do not reach in; a private type gives outsiders
nothing. `bypass group access`, granted by the migration to every role holding
`administer site`, skips group rules. One rule source answers the item check
`ItemService::check_access` asks, before the published fast path, and builds
the SQL predicate Gather now applies inside its query, so a listing where most
candidates are hidden fills its pages instead of coming up short.
`group_access_agreement_test` holds the two equal over a matrix of users,
items and operations. A site with no group types runs exactly the SQL it ran
before. See `docs/groups.md`.
