## A site's owner reads the site's own audit trail

**Who this affects:** a network that hosts several sites, and whoever maintains a
plugin that reads the audit log or the tool invocations. A single site's two reports
are as they were. Its audit log has two more columns, `tenant_id` and `by_network`, so
the JSON of a gather over `audit_log` that lists every column has two more keys.

**What changed:** the audit log and the tool invocations name the site of each row.
On a site's own host `/admin/reports/audit` and `/admin/reports/tools` list that
site's rows to whoever holds `view site audit trail`, and the upgrade gives that
permission to the `owner` role of every site. The main site's two reports list every
site's rows, as before, with a new Site column and filter.

- **What owners will see.** Every change made on their site from the upgrade on, with
  the name of the account and the address it came from, as you see them. What you or
  another network administrator did to the site shows as "Network administrator", with
  no name and no address, and of a tool you called there the site keeps the ids,
  numbers and switches you gave it and none of the text. Your own report, and a gather
  over the audit log on the main site, show all of it. The `owner` role is the site's administrator, so it reads the
  trail whether or not it lists the permission; other roles of the site do not, until
  they are given it.
- **Rows from before** name no site and stay yours alone. Cron gives each its site when
  it is certain, some fifty thousand rows of each table per run: from the item or
  comment it is about, or from the account that acted when the row is from after the
  upgrade that gave every account a site of its own. The rest stay with you, under
  **No site** in the new filter. Each row that gets a site is rewritten once, so for
  that while expect more write ahead log and work for autovacuum on the two tables.
- **A row written by the release before** after the migration names no site either, and
  is yours alone until cron places it. "Every site has its own item types" needs
  every server stopped, so an upgrade that takes both should leave none.
- **Migrations.** Two columns are added to each table, and one index to each is built
  without blocking writes. The audit log's index is built by the plugin's migration, so
  with a plugins directory of the release before there is none, and the site's report is
  slow on a large log until the new directory is migrated. If the build of either
  index, `idx_audit_log_site` or `idx_tool_invocation_site`, is interrupted, clear what
  it left as `docs/deployment/upgrades.md` says for a concurrent index build, and
  migrate again. For the plugin's index the next run prints the command.
- **Plugins of your own.** On a site's own host the kernel now refuses, with the error
  `table-not-declared`, a plugin's SQL or structured call that writes `audit_log`, or
  that reads or writes `tool_invocation`, `erased_account` or `audit_network_actor`. A
  plugin's `SELECT` from `audit_log` there answers with that site's rows alone. On the
  main site and on a single site nothing is refused that was not before. To find the
  calls, search your plugins' sources:

  ```sh
  grep -rnE 'audit_log|tool_invocation|erased_account' path/to/your/plugins --include='*.rs' --include='*.toml'
  ```

  To record a change, make it through the kernel's own services, which write the row.
- **Restoring a backup from before this release** and loading a newer list of erased
  accounts into it: see "Backups" in `docs/deployment/data-retention.md`.

