Item access is now decided by one pure function, `decide_item_access`, and
every SQL query that picks out the items a viewer may see is held to it by a
test that generates 2,000 items and 30 viewers. `check_access` gathers the
facts (the viewer, the item, its stage, its groups and the plugins' answers)
and returns the function's answer, and the group rules no longer keep a
decision of their own. No item check answers differently.

The test found two listings that disagreed with the item check, both fixed at
the root:

Search left out every item on an Internal stage for everyone but an
administrator, even after the request had switched an editor holding `use
stages` to that stage: an editor searching on the Internal stage now finds the
items there they may open. Search also built its own simplified rule rather
than the item check's, so a holder of `view any content` (or of `view any`
or `view own` for a single type) did not find the unpublished items they may
open, and a viewer without `access content` was counted, and briefly shown
before the per page check dropped them, published items they may not open.
Search now uses the site rule generated from the same table of role grants
the item check reads.

Search now also takes in the plugins' `tap_item_access` answers on the rows a
plugin may decide: a blog author finds their own unpublished posts, which the
blog plugin opens to them, and an item a plugin refuses the viewer is neither
shown nor counted in the total. Results and totals are what the item check
allows on the requested stages.

The MCP `trovato://recent-items` resource listed every published Live item,
including the content of private groups and of groups that show their content
to members only. It now applies the group rules in its query, so a caller
sees only the items they may open.

Gather no longer narrows an anonymous visitor who holds a type grant under
its older name (`view article content`) to published items: they find the
unpublished items of that type the item check shows them, as a holder of
`view any article` already did.
