# Audit log

The `trovato_audit_log` plugin keeps a record of who changed what. While it is
on, the kernel writes one row each time an item, comment, account, role or role
permission, URL alias, redirect, menu link, tile, stage or import is created,
changed, published or deleted. Each row holds the time, the account that acted,
the action, the type and id of what changed, the address the request came from
and some details.

**On by default:** yes. The default applies only when a site first discovers the plugin; turn it on or off at **Plugins** (`/admin/plugins`) or with `trovato plugin enable trovato_audit_log` / `trovato plugin disable trovato_audit_log`.

## Configuring it

There are no settings. The one screen is the report:

- **Reports, Audit log** (`/admin/reports/audit`): the rows, newest first, with
  a filter over the action, type, id and user name, sortable columns and a
  pager. On a hosted site's own address it lists what was done on that site. On
  the main site of a hosted network it lists every site's rows, with a column
  and a filter for the site.

Two things the kernel decides for it:

- Rows older than 90 days are removed by cron. The period is fixed.
- `CLIENT_IP_STORAGE` (`full`, the default, `truncated` or `none`) sets how much
  of each address is stored, here as everywhere else.

An account's rows are included in its data export: on a hosted site's own
address, the rows of that site. A network administrator's export, asked for on the
main site, has the rows they left on every site.

On a hosted network each row names its site. A row written before the network was
upgraded to that has no site until cron finds one it is certain of, and until then
only the network's operator sees it. What a network administrator does to a site is
in that site's log as **Network administrator**, with no name and no address; the
operator's own report, and a gather over `audit_log` on the main site, show who it was.

## Permissions

- `view audit log`: open the audit log report on a single site or on the main site.
- `view site audit trail`: open it on a hosted site's own address. Every site's
  `owner` role holds it. It opens the tool invocations report there too.

## With nothing configured

It works at once with nothing to set: every change listed above is recorded
from the moment the plugin is on, and nothing is visible to anyone without
one of the two permissions. A change made while it is off is not recorded, and is not
filled in later. A change a plugin writes to a table directly, rather than
through the kernel's own services, is never recorded. If writing a
row fails, the error is logged and the change itself still goes ahead.

## More

- [Part 4, Step 6: Who did what](../tutorial/part-04-editorial-engine.md#step-6-who-did-what) reads the log after a round of editing, and shows what it leaves out.
