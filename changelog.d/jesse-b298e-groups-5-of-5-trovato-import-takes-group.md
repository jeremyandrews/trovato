`trovato import` now takes groups. The import file has four new record types,
`grouptype`, `membership`, `invitation` and `relationship`, beside the `item`
records that are the groups themselves: group types with their roles and
limits, memberships with their state, individual roles and created date, open
invitations, and items placed in groups. An import checks `max_members`,
cardinality, roles and references as the group service does and reports a
violation with its line number instead of dropping the row, keeps `group_stats`
right, and is idempotent: a rerun changes nothing. `trovato export groups`
writes the same records, so an export imported into a site without its groups
reproduces every group, member, role and relationship. The import format page
documents the records, and the migration guide gains a worked example and a
table for moving from Drupal Group or Organic Groups.
