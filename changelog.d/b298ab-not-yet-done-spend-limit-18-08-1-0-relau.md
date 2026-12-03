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

Groups are hardened ([#418](https://github.com/jeremyandrews/trovato/pull/418)). A group is now created with its counts and its
creator's membership in the item's own transaction, so no reader sees it
without them and a failure leaves nothing behind; a creator role listed twice
is refused when the type is saved. The counts move by what each change adds
or removes instead of recounting the group, so a write costs the same in a
group of any size and composes with the delete triggers instead of
overwriting their correction; deleting a pending or invited user now moves
the group's last activity too. Changing a group type and adding content to
its groups are serialized on the stored type, so a content type cannot be
dropped while an item of it is being added. A Gather that narrows an
anonymous visitor to published rows no longer does so when a group grants
that visitor unpublished items, so the listing shows what the item page
allows. Gather reads group facts on its own connection, holds one row at a
time again on a site with no group types, and group facts answer only for
the viewer, operation and items they were fetched for.
