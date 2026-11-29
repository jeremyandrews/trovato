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
The denylist of secret-bearing tables still wins. A definition over one of
these tables that has no stages must say `"stage_aware": false` and is
refused by name otherwise; the four plugin seeds never said it, and a
migration in each plugin now does.
