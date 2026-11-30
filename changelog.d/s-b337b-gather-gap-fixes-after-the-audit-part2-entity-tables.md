The admin listings that read a table other than `item` answer again.
`/gather/core.url_aliases`, `/gather/core.comment_list`, and the
`comment_admin_list`, `category_admin_list`, `redirect_admin_list` and
`audit_log_admin` gathers the plugins seed all answered 500 with "base table
is not a content table": the rule that a gather reads only `item` or a record
type, added to stop a gather reading any table it named, left no way for the
shipped listings over `comment`, `url_alias`, `category`, `redirect` and
`audit_log` to run.

Those five tables are now a short allowlist, each read only by a viewer
holding the permission its own admin screen takes (`administer comments`,
`administer site`, `administer categories`, `administer redirects`,
`view audit log`). The permission is checked when the gather runs, not only
at its page, so an include or a tile cannot reach the table without it, and a
weaker permission a definition declares adds to it rather than replacing it.
The denylist of secret-bearing tables still wins. These rows skip the item
access pass, so such a gather may not join `item` or `item_translation`, and
a table with no stages is read whole whatever the definition's `stage_aware`
says, as a plugin's own table already is; the four plugin seeds leave it
unset, which would otherwise have failed on a missing `stage_id` column.
