Each site of a hosted network has its own audit trail (BG57s26). Every row of the
audit log and of the tool invocations names the site it is of, and a site's owner
reads the site's own at `/admin/reports/audit` and `/admin/reports/tools` on the
site's host, with the new permission `view site audit trail`, which every site's
`owner` role is given. What a network administrator does to a site is in its trail
as "Network administrator", with no name and no address. The operator still reads
every row on the main site, now with a column and a filter for the site. What the
network's screens do to a site (its domains, members, plugins and state) is
recorded for the first time. Older rows get their site from a cron task where it is
certain, and stay the operator's where it is not. The list of erased accounts names
each account's site. A plugin's migration file that starts with `-- no-transaction`
runs outside a transaction, so a plugin can build an index without blocking writes.
A single site's reports are unchanged. See `UPGRADING.md`.
