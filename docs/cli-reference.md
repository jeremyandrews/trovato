# Command line reference

Every command reads the same settings as the server (environment, or `.env` in
the working directory); `DATABASE_URL` is always required. `trovato --help`
and `trovato <command> --help` print the same, from the binary.

## Who a command acts as

A command acts as a named account, never as a special id. By default it is the
`system` service account, which holds only what the `system` role grants (see
[admin permissions](admin-permissions.md)). `--as <user>` runs it as that
person instead (an active account on the network, never a service account),
with exactly the access their roles grant; an administrator keeps the
administrator's.

Which commands ask: `item delete` and `item revision-delete` decide with the
account's access on the item's own site (without `--as`, that site's own
`system` account, so a network grant never reaches a site), and `stage`
refuses a `--as` account without `publish stages`. The commands that administer
the install itself (`user`, `site`, `plugin`, `migrate`, `import`, `config`,
and `stage` without `--as`) act with the database access whoever runs them
already has. Configuration import authors what it writes as the `system`
account; the content importer keeps each record's own author.

| Command | What it does |
|---|---|
| `trovato` / `trovato serve` | Start the HTTP server. |
| `trovato migrate` | Apply pending kernel and plugin migrations. |
| `trovato plugin new <name>` | Scaffold a plugin under `plugins/`. |
| `trovato plugin list` | List discovered plugins and their status, then the plugins that do not load and why. It compiles the enabled plugins to find out: one that fails reads `enabled, failed to load`. On a site with kernel migrations to run it applies none and does not check the routes, so a new release can list a site before the upgrade. |
| `trovato plugin check` | Say which plugins on the search path would not load, and why, from `PLUGINS_DIR` and `PLUGIN_OVERRIDES` alone: it needs no database or Redis and writes nothing. Fails when one would not load, so it can run with a new release before an upgrade. |
| `trovato plugin install <name>` | Run a plugin's migrations and enable it: its `tap_install`, then `tap_enable`, run. |
| `trovato plugin migrate [<name>]` | Run pending migrations for one plugin, or all. |
| `trovato plugin enable <name>` / `disable <name>` | Change a plugin's stored status (servers apply it on restart), calling its `tap_enable` (after its pending migrations, and `tap_install` on a first enable) or `tap_disable`. A failed `tap_enable` leaves it disabled and is the command's error; a failed `tap_disable` is printed and the plugin is disabled anyway. When the plugins cannot be loaded, `disable` still stores the plugin disabled, without its `tap_disable`, and says so. |
| `trovato plugin uninstall <name>` | Uninstall a disabled plugin: its `tap_uninstall` runs, then the tables its applied migrations created are dropped and those migrations forgotten. Its permissions are taken from every role, on hosted sites too, and their names are free for another plugin. It stays installed and disabled; enabling it again sets it up afresh. Refused while it is enabled, and when the tables cannot be known (its files are gone or a migration cannot be read). |
| `trovato config export [<dir>] [--clean] [--site <name>]` | Export the main site's configuration and content to YAML; with `--site`, one other site's own only. |
| `trovato config import [<dir>] [--dry-run] [--skip-unchanged] [--site <name>]` | Import configuration from YAML; with `--site`, into that site and nowhere else. `--dry-run` writes nothing and lists what the import would change in each item type ([below](#trovato-config-import---dry-run)); an import never removes a field that items hold values in. With `--skip-unchanged`, a file the site already holds exactly is left alone and counted as `unchanged` (an import with `--site` always does this); a role is always written. |
| `trovato install --admin-user <user> [--admin-mail <address>] --admin-password-stdin --site-name <name> [--site-mail <address>]` | Create the first administrator and complete the site step, with no browser involved. Idempotent: does nothing on an already installed site. |
| `trovato user create <user> [--mail <address>] [--role <role>]... [--blocked] [--no-password]` | Create an account, as the admin "Add user" form does; the password is read from stdin. |
| `trovato user reset-password <user> [<password>] [--site <name>]` | Set a password (read from stdin if omitted), end the user's sessions and clear a sign in lock. With `--site`, the account of that site; without it, the network's. |
| `trovato user unlock <user> [--site <name>]` | Clear the lock too many wrong passwords or codes put on an account's sign in, typed as its username or its email address, from every address; says whether there was one. The password is not changed. With `--site`, the account of that site; without it, the network's. |
| `trovato user reset-second-factor <user> [--passkeys] [--site <name>]` | Take the second factor off an account whose owner lost their phone and recovery codes, or whose server lost its `ENCRYPTION_KEY` (this command needs none): deletes the app's key and the recovery codes, ends the account's sessions, and records it. The password alone signs in again, to the pages that set up a new factor when one of the account's roles requires one. With `--passkeys`, removes the account's passkeys too. An account without a second factor is left alone, and the command says so. With `--site`, the account of that site; without it, the network's. |
| `trovato user replay-erasures` | Delete again every account the erasure ledger lists that exists in the database. Run it right after restoring a backup. See [data retention](deployment/data-retention.md). |
| `trovato user role-add <user> <role>` (alias `grant-role`) / `role-remove <user> <role>` / `roles <user>` | Manage a user's roles. `role-add <user> <role>` with a role that has the every permission setting (`administrator` unless an ordinary role already held the name) is the way back in when no active user holds an administrator role; it needs shell access. `role-remove` refuses to take the last administrator role from the last active holder. |
| `trovato site create <machine_name> --owner <user> [--owner-mail <address>] [--name <name>] [--domain <host>]` | Create a site, seed its owner, author and moderator roles and its main menu, give it a copy of each ordinary network role and of each item type the main site wrote, and create the owner as an account of the site (no password) holding `owner`. |
| `trovato site domain add <machine_name> <hostname>` | Route a further host name to an existing site; only `default` may take the `BASE_DOMAIN` apex. |
| `trovato site domain primary <machine_name> <hostname>` / `remove <machine_name> <hostname>` | Make one of a site's domains its primary (the address its links name), or remove a domain that is not the primary; each says whether anything changed. |
| `trovato site plugin enable <machine_name> <plugin>` / `disable <machine_name> <plugin>` | Switch a `site_choice` or `operator_assigned` plugin on one site, live; enabling is refused when another plugin on the site serves one of its route shapes. The plugin's `tap_enable` or `tap_disable` runs on that site alone. |
| `trovato site member add <machine_name> <username_or_email> --role <role>...` / `member list <machine_name>` | Add an account to a site holding one or more of its roles (the same answer whether or not the account exists); list the site's members. |
| `trovato site role add <machine_name> <role> [--permission <p>]...` | Add a role of the site's own, or permissions to one; a network only permission is refused. Prints `grants added: <n>`. |
| `trovato site role list <machine_name> [<role>] [--json]` | List the site's own roles and their permissions, one grant a line, sorted. |
| `trovato site role remove <machine_name> <role> [--permission <p>]...` | Take permissions from a site role (prints `grants removed: <n>`), or with no `--permission` delete a role the site added. |
| `trovato site adopt-template <machine_name> <kind> <id> [--replace]` | Give an existing site its own copy of a network template; the kinds are `role`, `item_type`, `group_type`, `category` and `gather`. Run again it changes nothing; `--replace` makes the copy as the template is now and prints what it added and removed. |
| `trovato site catalogue [--json]` | List what the kernel and the enabled plugins ship (item types, gathers, text formats): owner, kind, id and `shipped`, `edited` or `missing`. |
| `trovato site item list <machine_name> [--type <t>] [--status published\|unpublished] [--after <id>] [--limit <n>] [--json]` | List one site's items, read only, by id, a page at a time. |
| `trovato site disable <machine_name>` / `enable <machine_name>` | Disable a site (503 "not available" to all but its members) or enable it again, live. |
| `trovato site static import <machine_name> <directory>` | Make a site's own static files, served under `/static/` on its addresses only, match a directory. |
| `trovato site static list <machine_name>` | List a site's static files: path, size and SHA-256. |
| `trovato site limits <machine_name> [--requests <n>] [--writes <n>] [--cache-share <percent>] [--clear]` | Show a site's request and write budgets a minute and its cache share, set any (the others kept), or give it the install defaults again, live; `default` is the network, which has only a share. |
| `trovato site limits --default-cache-share <percent>` | Set the install wide cache share, live. |
| `trovato site limits --report` | Print every site that met a limit in the last 7 days, busiest in the last 24 hours first. |
| `trovato mail limits [<site>] [--hourly <n>] [--daily <n>] [--transactional-hourly <n>] [--clear]` | List the sites, or show or set one site's own sending limits. |
| `trovato mail suppress <address> [--detail <note>]` / `suppressed <address>` / `unsuppress <address>` | Stop all mail to an address from every site, say whether it is stopped, or allow it again. |
| `trovato queue-runner enable [--poll-interval-secs <n>]` / `disable` / `show` | Turn the resident queue runner on or off, as **Reports > Cron** does. |
| `trovato locale import --language <lang> <file.po>` | Import a `.po` file's interface translations into one language. |
| `trovato cache clear [--kind <kind>]...` | Tell every running server to drop its in-memory caches (all kinds, or the ones named). |
| `trovato item revision-delete <item> <revision>` | Delete a past revision of an item. |
| `trovato item delete <id>...` | Delete items through the kernel's delete, as the admin delete button does. |
| `trovato aggregates rebuild [<name>] [--site <name>]` | Recount the aggregate store (`tagged`: published items per tag; `comments`: comment items per item; `media_public_uses`: public uses per media item) and rewrite the tag index from the items' fields, for every site or one; online, idempotent. |
| `trovato references rebuild [--site <name>]` | Rewrite the item reference index (which items reference which) from the items' fields, for every site or one; online, idempotent. |
| `trovato stage list` / `review <stage> [--json] [--overwrite <entity>]... [--cancel-on-conflict]` | List the stages; show what publishing one would change, and the fingerprint to publish it. |
| `trovato stage publish <stage> --fingerprint <hex> [--overwrite <entity>]... [--cancel-on-conflict] [--json]` | Publish a stage exactly as reviewed; refused, with the new review, if anything changed since. |
| `trovato stage discard <stage> <entity>` / `publishes <stage> [--id <record>]` | Remove one entry from a stage, never touching Live; read the stage's publish records. |
| `trovato export users [--site <name>] [-o <file>]` | Write a site's own accounts (or the network's) as `user` import records: no password, no roles. `export groups` takes `--site` too. |
| `trovato import <file> [--dry-run] [--in-process] [--site <name>] [--skip-upload-limits]` | Import content from another site (users, items with their revisions and translations, comments, aliases, redirects, tiles, groups), keeping each record's id and dates; inside the running server when there is one. |
| `trovato export groups [--output <file>]` | Write the site's groups (types, groups, memberships with roles, open invitations, content relationships) as import records. |
| `trovato generate --items <N> --admin-password <PASSWORD>` | Write a deterministic test site of a given size (for performance tests and benchmarks); `--demo themes` writes the theme demo sites instead. |
| `trovato files migrate-to-s3 [--from <dir>] [--parallel <n>]` | Copy every uploaded file into the S3 bucket `FILE_STORAGE=s3` names, checked by SHA-256 and resumable. |

## `trovato migrate`

```
trovato migrate [--status | --dry-run | --check] [--servers-stopped] [--lock-timeout <SECONDS>]
               [--lock-attempts <N>] [--retry-backoff-ms <MS>]
```

Applies every pending kernel migration, then every pending migration of the
plugins the server would run: those enabled, plus new plugins it would
auto-enable. It prints `Applied <k> kernel and <p> plugin migration(s).` and
exits 0, or exits nonzero on any failure.

- **Safe from several places at once.** It takes one Postgres advisory lock for
  the whole run. A second run waits, then finds nothing to do. Plugin
  migrations run by `plugin install`, `plugin migrate`, `config import` and the
  server take the same lock.
- **Waiting holds nothing.** A second run polls for the lock rather than
  blocking on it, so it holds no snapshot that a `CREATE INDEX CONCURRENTLY`
  in the first run would wait for.
- **Idempotent.** Nothing pending: it does nothing and exits 0.
- `--status`: lists applied, pending and unknown migrations per kernel and
  plugin, and ends with `Pending: <n>`. Unknown ones were applied by a newer
  release. Takes no lock, writes nothing.
- `--dry-run`: lists what would be applied. Takes no lock, writes nothing.
- It refuses a schema that is more than one release behind, or that belongs to a
  newer release ([Skipping releases](../UPGRADING.md#skipping-releases)).
  `--servers-stopped` migrates one that is behind, within one major version: stop
  every server and take a backup first.
- `--check`: says whether this release may migrate the schema, and exits nonzero
  when it may not. Takes no lock, writes nothing.
- `--lock-timeout <SECONDS>` (default 1; 0 waits forever): how long one
  statement may wait for a table lock before it is cancelled and its
  transaction rolls back. It does not apply to the wait for another run, which polls
  the lock. A `-- no-transaction` migration (a concurrent index build)
  runs without it, and it is put back for every other migration.
- One statement of a plugin's migration may run for 30 minutes
  (`PLUGIN_MIGRATION_STATEMENT_TIMEOUT_SECS`); past that the plugin's migrations
  roll back and the command fails. The kernel's own migrations, and a plugin's
  `-- no-transaction` one, have no such limit.
- `--lock-attempts <N>` (default 20) and `--retry-backoff-ms <MS>` (default
  100): a statement cancelled on the lock timeout is tried again in a fresh
  transaction, after a random wait up to the backoff, which doubles each try
  and is capped at 5 seconds. Each kernel file and each plugin gets its own
  attempts. A migration that is out of attempts fails the command and
  leaves the release that is serving untouched. The error names the table it
  waited for and the backend holding it, with that backend's query up to its
  first literal value, when a second connection could read them during the
  wait; with no connection to spare it reports the timeout alone. The server runs its own start
  time migrations under the same defaults.
- It refuses when a migration is marked failed (dirty), was edited after it
  was applied, or was applied by a newer release and named incompatible. These
  are checked before anything is applied, so a refusal changes nothing. (On a
  fresh database, a plugin that becomes eligible only once the kernel
  migrations have created `plugin_status` is checked just before its own
  migrations run.)

It needs Postgres only, not Redis.

## `MIGRATE_ON_START`

With `MIGRATE_ON_START=true` (the default), `serve` applies pending kernel and
plugin migrations when it starts, and the `plugin`, `config` and `user`
commands that use the database apply pending kernel migrations, as they always
have. With `false`, `serve` never changes the schema: it waits, answering
`/health/live` 200 and `/health/ready` 503, until `trovato migrate` has run. The
other commands refuse to run on a kernel schema that is behind, and say so.
Once it is current, `plugin install`, `plugin migrate` and `config import`
apply the plugin migrations they need, under the lock.

Enabling a plugin (`plugin enable`, the admin UI, a config import) runs its
pending migrations first, under the lock, so its `tap_enable` finds its
tables and a server that restarts afterwards has nothing left to apply for
it, `MIGRATE_ON_START=false` or not.

See [docs/deployment/upgrades.md](deployment/upgrades.md).

## `trovato install`

```
trovato install --admin-user <user> [--admin-mail <address>] --admin-password-stdin \
  --site-name <name> [--site-mail <address>]
```

Takes a fresh database all the way to a working, installed site with no
browser involved: it creates the first administrator and does the site step
the web installer's second page does (site name, site mail, and marking the
site installed), through the same service code both callers share. Meant to
run once before `serve` in a container's start command, and safe to leave
there on every start:

- **Idempotent.** On a site that is already installed, it prints that and
  exits 0, changing nothing. A site with an administrator but no site step
  done yet (an interrupted earlier run, or the web installer's first step run
  by hand) completes only the missing step; it never creates a second
  administrator.
- **Says when `ENCRYPTION_KEY` is missing.** The administrator's role requires a
  second factor, and an authenticator app needs the key. The command writes no
  configuration and never makes or prints a key: without one it says to set
  `ENCRYPTION_KEY` to the output of `openssl rand -hex 32` and restart.
- **Migrates first.** Like the other commands here, it runs pending kernel
  migrations before touching anything else, or refuses with
  `trovato migrate`'s own message when `MIGRATE_ON_START=false` and the schema
  is behind.
- **The password is never a command line argument.** Give
  `--admin-password-stdin` and pipe it in, as `trovato user create` and
  `trovato user reset-password` already ask for a password:

  ```sh
  printf '%s\n' "$ADMIN_PASSWORD" | trovato install \
    --admin-user admin --admin-mail admin@example.com --admin-password-stdin \
    --site-name "My Site"
  ```

  It must be 12 to 128 characters, the same rule the web form's password field
  enforces.
- **Every value also has an environment variable**, read when its flag is
  left out (a flag wins over its variable): `TROVATO_INSTALL_ADMIN_USER`,
  `TROVATO_INSTALL_ADMIN_MAIL`, `TROVATO_INSTALL_SITE_NAME`,
  `TROVATO_INSTALL_SITE_MAIL`. The password has one too, but it names a file
  rather than holding the password itself, so the password is still never
  sitting in a bare environment variable: `TROVATO_INSTALL_ADMIN_PASSWORD_FILE`
  points at a file whose contents are the password. Useful for a container
  orchestrator that mounts a secret as a file:

  ```yaml
  command: ["sh", "-c", "trovato install && trovato serve"]
  environment:
    TROVATO_INSTALL_ADMIN_USER: admin
    TROVATO_INSTALL_ADMIN_MAIL: admin@example.com
    TROVATO_INSTALL_ADMIN_PASSWORD_FILE: /run/secrets/admin-password
    TROVATO_INSTALL_SITE_NAME: My Site
  ```

`--admin-mail` (or `TROVATO_INSTALL_ADMIN_MAIL`) is optional, as the address
is for any other account. Left out, the administrator is created with no
email address, and the command says so on one line: such an account gets no
mail and cannot reset its password by email, so keep its password somewhere
safe or give it an address later from its edit page. An address that is
given must be valid and not already in use; a malformed one exits nonzero
with nothing created. The web installer's email field is optional in the
same way.

```sh
printf '%s\n' "$ADMIN_PASSWORD" | trovato install \
  --admin-user admin --admin-password-stdin --site-name "My Site"
```

The account is created through the same user service `trovato user create`
uses, so an enabled plugin's `tap_user_register` and the audit trail see it
exactly as they would see one the web installer created.

## `trovato user create`

```
trovato user create <user> [--mail <address>] [--role <role>]... [--blocked] [--no-password]
```

Creates an account with the checks the admin "Add user" form makes, and writes
it the way that form does: through the site's user service, so the enabled
plugins see `tap_user_register` and the audit trail records the account, and
each `--role` grant is audited as the form's role checkboxes are. The command
builds the full server state to do that, the way `serve` starts, so it takes as
long as a server's start.

The password is read from one line of stdin, never from the command line:

```sh
printf '%s\n' "$NEW_PASSWORD" | trovato user create ada --mail ada@example.com --role editor
```

It must be 12 to 128 characters, as on the form. With `--no-password` nothing
is read and the account has no password: it cannot sign in until
`trovato user reset-password <user>` or a password reset sets one.
`--blocked` creates the account blocked. The command never creates an administrator.

At a terminal the password is not shown as it is typed.

`--mail` is optional, as on the form: without one the account logs in by name
only, and anything that would mail it simply does not. The command exits 1 and
creates nothing when the name is empty, the name or a given address already
belongs to an account (compared case-insensitively), the password is too short
or too long, or a role does not exist; it prints every problem at once, in the
form's words. Leaving out the name altogether is a usage error, which exits 2
as every command's usage errors do. An access rule blocking the name or
address is a warning, as on the form, not a refusal.

The account is written before its roles. If a role cannot be granted after all
(it was deleted in between, or the database refused), the command still grants
the others, then exits 1, saying the account exists and printing the
`trovato user role-add` command for each role it is missing. Running
`user create` again would only be refused, since the name is now taken.

## `trovato site create`

```
trovato site create <machine_name> --owner <user> [--owner-mail <address>] [--name <name>] [--domain <host>]
```

Creates a site (BG4 part a, hosted tenancy): a tenant row, its primary domain
under `BASE_DOMAIN` (`{machine_name}.{BASE_DOMAIN}`, when `BASE_DOMAIN` is
set), an optional custom domain, the site's own `owner`, `author` and
`moderator` roles, its main menu (Home, and the posts at `/blog` when the site already
runs `trovato_blog`), and `--owner`: a new account of that name (with
`--owner-mail` as its address) on the new site, a member holding `owner`
there. The account belongs to the site, not the network, and has no password:
set one with `trovato user reset-password --site <machine_name> <user>`, after
which it signs in on the site's own host only. Serves at once, with no restart, see
[`docs/deployment/hosted-tenancy.md`](deployment/hosted-tenancy.md). Only
meaningful once `TENANT_RESOLUTION_METHOD=host`; a single-site install never
needs this command.

`machine_name` must be a lowercase slug (letters, digits, `-`, `_`). A custom
domain is refused if it is `BASE_DOMAIN`, a subdomain of it, `NETWORK_HOST`,
or a reserved name. There is no admin screen for this yet; the CLI is the
only way to create a site today.

## `trovato site domain add`

```
trovato site domain add <machine_name> <hostname>
```

Adds `hostname` to an existing site as a further, non-primary domain,
served with no restart (running servers pick it up within a poll), through `services::tenant_service::add_domain`.
It is refused for the same names `site create --domain` refuses, and for a
name another site already holds (the error names that site). One exception:
`default`, the main site, may take the bare `BASE_DOMAIN`, so the
main site's front page answers there too
([the main site's front page](deployment/hosted-tenancy.md#the-main-sites-front-page)).
`NETWORK_HOST` is refused for every site. The site's address, and the
network's (`SITE_URL`), stay as they were.

## `trovato site domain primary` and `remove`

```
trovato site domain primary <machine_name> <hostname>
trovato site domain remove <machine_name> <hostname>
```

`primary` makes `hostname`, already one of the site's domains, its primary
domain: the address the site's absolute links name (feeds, the sitemap,
`robots.txt`, canonical links). The old primary stays a domain of the site.
It prints `<hostname> is now the primary domain of <site>.`, or, when it
already was, `... is already the primary domain of <site>; nothing changed.`

`remove` removes a domain that is not the primary: the host answers the
unknown host's 404 once every server has reloaded its domain map. It prints
`<hostname> has been removed from <site>.`

Both call the services the network admin screen calls
(`tenant_service::set_primary_domain` and `remove_domain`), take effect
within a poll with no restart, and refuse with the screen's own messages: a
name that is not one of the site's domains ("That domain is not one of this
site's domains."), and, for `remove`, the primary ("The primary domain
cannot be removed. Make another domain primary first."). To retire a site's
address, make another domain primary, then remove the old one.

## `trovato site limits`

```
trovato site limits <machine_name>
trovato site limits <machine_name> [--requests <n>] [--writes <n>] [--cache-share <percent>]
trovato site limits <machine_name> --clear
trovato site limits --default-cache-share <percent>
trovato site limits --report
```

A site's own budget in `host` mode: the requests a minute its host answers
(static files aside) and the writes a minute among them, counted across every
server. Without options it prints the site's budgets; `--requests` and
`--writes` set the one given and keep the other; `--clear` gives the site the
install wide defaults again (30,000 requests and 1,200 writes a minute, or
`TROVATO_RATE_LIMIT_SITE` and `TROVATO_RATE_LIMIT_SITE_WRITES`). A budget of
0 is refused. A site over its budget answers `429` with `Retry-After` on its
own host only. The change reaches every server within a second. See
[hosted tenancy](deployment/hosted-tenancy.md#a-request-budget-per-site).

`--cache-share` sets the site's share of the redirect cache and of the alias
cache, a percentage from 1 to 100 (anything else is refused); `--clear` drops
it with the budgets. `default` names the network itself: it takes
`--cache-share` and `--clear`, and refuses a budget, since the network host
has none. `--default-cache-share` sets the share of every site without its
own (the `rate_limit.site_cache_share` setting, default 20;
`TROVATO_RATE_LIMIT_SITE_CACHE_SHARE` wins over it where it is set). A
lowered share evicts nothing. See
[the cache share](deployment/hosted-tenancy.md#the-cache-share).

`--report` prints the network administrator's limit report as tab separated
text: every site that met a limit in the last seven days, most events in the
last 24 hours first, each kind's counts as hour/day/week, the limits it has
now (`(own)` marks its own), its cache fill (`-` from the command line, which
serves nothing), `always triggering` for a site that met a limit in at least
20 of the last 24 hours, and the command that changes its limits. The same
report is at `/admin/network/limits`. See
[when a site keeps hitting its limit](deployment/hosted-tenancy.md#when-a-site-keeps-hitting-its-limit).

## `trovato site member`, `role`, `disable` and `enable`

```
trovato site member add <machine_name> <username_or_email> --role <role> [--role <role>]...
trovato site member list <machine_name>
trovato site role add <machine_name> <role> [--permission <permission>]...
trovato site role list <machine_name> [<role>] [--json]
trovato site role remove <machine_name> <role> [--permission <permission>]...
trovato site disable <machine_name>
trovato site enable <machine_name>
```

Hosted tenancy part 8, through `services::site_roles`, the functions the
site's own role screens and tools share. A site's roles are ordinary roles that belong to
that site: they grant their permissions on that site only, and a group
type maps to them by name there.

- `member add` makes the account of the site with that exact username or email
  (the site's own accounts only, never the network's or another site's) a member
  of the site holding each `--role` (at least one, each one of the site's
  own roles). It prints the same line whether or not such
  an account exists, so it never tells anyone which accounts the network
  has. An unknown role or site is an error.
- `member list` prints each active member's username, email and roles on
  the site, from the site's own memberships only.
- `role add` creates the site's role, or adds permissions to it. A network
  only permission (`administer site`, `administer users`, `administer text
  formats`, `administer themes`, `use full_html`, stages, and the rest of
  `models::role::NETWORK_ONLY_PERMISSIONS`) is refused, and nothing is
  written. It prints `grants added: <n>`, the permissions the role did not
  hold before, so a setup script run again reports `grants added: 0`.
  `administer site members` is refused for `anonymous` and `authenticated`,
  which everyone they name holds.
- `role list` prints every role of the site's own (or only `<role>`) with the
  permissions stored for it, one grant a line as `<role><TAB><permission>`,
  a role holding nothing as its name alone, sorted by byte order. `--json`
  prints `[{"role": ..., "permissions": [...]}, ...]` instead. Another site's
  roles and the network's are never listed. Plain output replaces control
  characters with spaces. JSON preserves the original strings.
- `role remove` with `--permission` takes those permissions from the role and
  prints `grants removed: <n>`, the grants it held; a rerun prints
  `grants removed: 0`. Without `--permission` it deletes a role the site
  added, with its grants and every member's assignment of it. The roles
  every site has, `owner`, `author`, `moderator`, `anonymous` and
  `authenticated`, are refused with the reason; take permissions from
  them instead. The `owner` role always keeps `access administration pages`
  and `administer site members`: taking either is refused, so that someone can
  always manage the site. When a role or grant is removed the command sends a purge
  to the configured edge cache plugin before it exits.
- `disable` makes the site answer `503` "not available" to every visitor but
  its own members, who still sign in on its host and read its content;
  `enable` restores it. Both are live on every server within a poll.

The default tenant is the network itself and is refused by all of these;
its roles are the network's (`trovato user role-add`).

## `trovato site adopt-template` and `trovato site catalogue`

```
trovato site adopt-template <machine_name> <kind> <id> [--replace]
trovato site catalogue [--json]
```

Hosted tenancy part S4, through `services::site_templates` and `catalogue`.

- `adopt-template` gives an existing site its own copy of a network template.
  The kinds are `role`, whose `<id>` is the network role's machine name,
  `item_type`, whose `<id>` is the machine name of a type the main site wrote,
  `group_type`, whose `<id>` is the machine name of a group type of the main site,
  `category`, whose `<id>` is the machine name of a category of the main site, and
  `gather`, whose `<id>` is the id of a gather the main site marked "Copy to new
  sites". A gather whose route or feed path another gather of the site has is refused,
  naming it. A
  category is copied without its tags; `--replace` gives the site's own the main
  site's name, description, hierarchy, weight and tag type, prints which changed and
  keeps its tags. It is refused, and changes nothing, when the tag type would change
  and the category has tags: a tag keeps its type. `stages` is not replaced, and one
  that belongs to a group is not copied.
  A type is copied with all its fields, and with the comment type its comments
  are of when the site has none of that name; a site that has one of the name keeps it,
  and with `--replace` it is made as the template is now, `added: ` and
  `removed: ` naming its fields, while the site's items keep what they hold. A type
  the kernel or a plugin ships is refused: every site has it.
  A group type is copied with its settings, roles and the permissions of those, and
  with each item type it names that the site has not. A site that has items of a type
  of the name, and no group type of it, is refused: they would become groups.
  `--replace` is refused while a group holds items of a type the template has dropped.
  For a role: a new
  site gets a copy of every ordinary network role when it is created; this is
  for a site made before the role existed. The copy holds the permissions a
  site role may hold of the network role's, is given to nobody, and records the
  role and a hash of what it held in `template_origin`. A site that has a role
  of that name already keeps it as it is and the command says nothing changed.
  With `--replace`, that role is given the network role's permissions: the
  command prints `added: ` and `removed: ` lines naming them, and writes the
  events every role change writes. The site's own AI permissions (`use ai`,
  `configure ai`, `view ai usage`) are never copied and never taken away by
  `--replace`: only the site's owner gives them. An unknown site, kind or role, an implicit
  or administrator role, a name every site has (`owner`, `author`,
  `moderator`, `system`) and a role holding no permission a site role may hold
  are refused, and nothing changes.
- `catalogue` lists every item type, gather and text format the kernel and
  the enabled plugins ship, as `owner`, `kind`, `id` and `state`, tab
  separated: `shipped` when the stored definition is what the code shipped,
  `edited` when the main site has changed it since, `missing` when it is not
  stored.
  `--json` adds the shipped and the stored hash. The hashes ship with the code
  (`crates/kernel/catalogue/`) and every start writes them to
  `catalogue_definition`.

## `trovato site item list`

```
trovato site item list <machine_name> [--type <type>] [--status <status>]
                       [--after <id>] [--limit <n>] [--json]
```

Lists one site's items, read only, through the same item model and site
filter a request on the site's own host reads through, so an item of another
site never appears. One item a line: id, content type, `published` or
`unpublished`, title, canonical alias (`-` for none) and when it last changed
(a Unix timestamp), tab separated. The Live alias prefers the default
language and can fall back to another language. Plain output replaces
control characters with spaces. `--json` prints a JSON array of
`{"id", "type", "status", "title", "alias", "changed"}` with `status` 1 or 0.

Items come in id order, `--limit` at a time (100 unless given, at most 1000).
To read the next page, pass the last id printed as `--after`; a full page
ends with that hint on standard error. Each page reads the current data. Items
added with ids at or below the last id already printed will only appear
on a new traversal. `--type` keeps one content type, `--status` one status
(`published` or `1`, `unpublished` or `0`).

## `trovato site static`

```
trovato site static import <machine_name> <directory>
trovato site static list <machine_name>
```

A site's own static files: what its content links to under `/static/`, where
`STATIC_DIR` is one tree for the whole install. `<directory>/art/icon.svg` is
served as `/static/art/icon.svg` on the site's addresses, and on no other
site's nor the network's. The bytes go in the install's file store
(`FILE_STORAGE`), under the site's prefix, so every server has them at once and
nothing is restarted.

`import` makes the files match the directory: new and changed files are stored,
unchanged ones left alone, and files the directory does not hold **removed**. A
file whose stored object was lost is stored again. It
ends with `Static files of <site>: <n> stored, <n> unchanged, <n> removed.`

- **Every file is checked before any is stored.** One refused file refuses the
  directory, and each refused file is named with the reason.
- **Accepted types:** `svg`, `png`, `jpg`, `jpeg`, `gif`, `webp`, `avif`, `ico`,
  `pdf`, `md`, `txt`. HTML, JavaScript, stylesheets and fonts are not a site's to
  serve.
- **Refused paths:** under `pagefind/`, `themes/` or `plugins/`, which are the
  install's; a hidden file (its name starts with `.`); a name with `..`, a
  backslash or a control character, or that is not UTF-8; and a symbolic link
  that leaves the directory. A link inside it is followed.
- **The install's file wins.** A path that `STATIC_DIR` also has is stored and
  named in the output, and visitors keep getting the install's file. The command
  looks at its own `STATIC_DIR`, so run it with the server's settings.
- An SVG is sent with a policy that runs no script when it is opened directly.
- Files are cached for a day, like every static file, so a replaced file can
  show its old bytes that long in a browser or a CDN. Give it a new name to
  show it at once.

`default` names the network itself, or the one site of an install that is not a
network. `list` prints one file a line by path: path, size in bytes and SHA-256,
tab separated.

## `trovato cache clear`

```
trovato cache clear [--kind <kind>]...
```

Tells every running server to drop its in-memory caches, so a change written
straight to the database (SQL, a restore, a script) is served on the next
request instead of after the cache's time limit or a restart. With no `--kind`
it clears every kind; `--kind` may be given more than once. The kinds are the
fields of the Redis hash `cache:gen`: `permissions`, `users`, `items`,
`field_access`, `content_types`, `categories`, `gather`, `redirects`,
`locale`, `menus`, `text_formats`, `themes`, `site_config`, `languages`,
`tenant_domains` (the host-to-site map of hosted tenancy), `group_types` and
`lenses` (the stored lens configurations). Clearing
`site_config` also drops the search settings' copy in Redis.

It adds one to each kind's counter in `cache:gen`; every server reads the hash
every 250 ms and clears the caches whose counter changed
([multi-server](deployment/multi-server.md#how-a-change-on-one-server-reaches-the-others)).
The command then waits one second, four of those reads, before it returns, so
a request made after it reads the database. A server that cannot reach Redis
misses the bump and keeps its copies until their time limits.
It connects only to Redis (`DATABASE_URL` must still be set, as for every
command), and exits 1 when Redis cannot be reached. `config import`, `generate`
and the `plugin` and `user` commands that write end with the same clear, of the
kinds they may have written.

Which plugins run is not a cache: enabling or disabling one still takes a
restart.

## `trovato theme set`

```
trovato theme set <host>[,<host>...] <theme> [--settings <file.json>]
```

Puts the site that answers at `<host>` on `<theme>`, as a network
administrator saving the appearance screen would, with the same checks: the
theme must be one the site is offered, and every setting must be one the theme
declares ([themes](design/themes.md), "Settings schema"). The settings file is
a JSON object such as `{"palette": "seppia", "post_list": "titles"}`; left
out, the site keeps the settings it saved for that theme. A refusal prints the
save's own message, stores nothing and exits 1; an unknown host is refused
too. The settings and the theme are two saves, settings first: should the
second fail after the first (the theme withdrawn in that instant, a lost
connection), the site keeps its theme and the settings wait, stored for the
theme, as an owner's saved settings for a theme not chosen do. Several hosts,
separated by commas, are set in turn by one start of the command, which stops
at the first one refused and names it; the sites before it stay set. Under each
site it prints the stylesheet and the `<body>` classes its pages now have, to
check a page against. It ends with the clear of `themes` that `trovato cache clear` does, so
running servers serve the new sheet without a restart. The theme
accessibility job (`tests/theme-a11y/`) switches palettes with it. A site
already on the theme, with no settings file given, is left as it is: no new
revision of its look is recorded.

## `trovato theme offer`

```
trovato theme offer <theme> <site>
```

Offers `<theme>` to the site with the machine name `<site>` (`trovato site
list`), as a network administrator. A theme marked `extra_only` is offered to
no site until this names one, and then to that site alone
([themes](design/themes.md), "Theme choice"). It adds the theme to the site's
own `themes_extra` beside those already there and changes nothing else: the
site keeps the theme it uses until its owner, or `trovato theme set`, chooses
the new one. A theme that is not installed and a site that does not exist are
refused, with nothing stored and exit 1. Offering a theme the site was already
offered this way changes nothing and says so. When it changed something it ends
with the clear of `themes` that `trovato cache clear` does, so the site's appearance screen lists
the theme without a restart.

## `trovato mail`

```
trovato mail limits [<site>] [--hourly <n>] [--daily <n>] [--transactional-hourly <n>] [--clear]
trovato mail suppress <address> [--detail <note>]
trovato mail suppressed <address>
trovato mail unsuppress <address>
```

Network mail settings, for the network's operator
([mail](deployment/mail.md)). There is no admin page for them: they are set
for the whole network, not by any one site's administrators.

`limits` with no site lists the sites by machine name. With a site, it shows
the limits that apply and whether each is the site's own or the network
default (`MAIL_SITE_HOURLY_LIMIT` and its neighbours, as the shell running the
command has them). Given a limit, it sets the site's own and keeps the ones
not given. 0 means no limit. `--clear` drops the site's own limits, so the
defaults apply again.

`suppress` puts an address on the suppression list (reason `manual`, with the
note), so no site mails it; an address there for a complaint is widened to
all mail. `suppressed` says whether an address is on the list and why.
`unsuppress` takes it off. A malformed address is refused. Each change is
written to the site log, with the address masked.

## `trovato queue-runner`

```
trovato queue-runner enable [--poll-interval-secs <n>]
trovato queue-runner disable
trovato queue-runner show
```

The resident queue runner's setting, for a scripted setup; in the admin it is
the **Resident queue runner** form on **Reports > Cron**
(`/admin/reports/cron`). Both save through the same code, which refuses a
cycle outside 1 to 3600 seconds, and both write a `config` entry to the site
log. `enable` without `--poll-interval-secs` keeps the saved cycle (5 seconds
when none was saved). Each server starts the runner when it next starts
(unless it is still running one it started with), and its cron keeps
draining the queue until then; `disable` takes effect within
one cycle with no restart. What the runner does:
[Cadence: when does the queue drain?](plugin-queue.md#cadence-when-does-the-queue-drain).

## `trovato locale import`

```
trovato locale import --language <lang> <file.po>
```

Reads a gettext `.po` file and stores each translated entry as the
translation of its `msgid` into `<lang>`, adding it or replacing the one
stored (`locale_string`, the `trovato_locale` plugin's table, so the plugin
must be installed). `msgctxt` is the string's context; a plural entry's
`msgstr[n]` forms are stored in order. The header, entries marked
`#, fuzzy` and untranslated entries are skipped. A line that is not `.po`
stops the command before anything is written, naming the line. It ends with
the `locale` cache clear, so running servers show the new strings on the
next request. How the strings are used:
[Translating the interface](admin/translation.md#adding-a-translation).

## `trovato generate`

```
trovato generate --items <N> [--comments <N>] [--tags <N>] [--users <N>]
                 [--media <N>] [--menu-links <N>] [--tiles <N>] [--seed <N>]
                 [--batch <ROWS>] [--parallel <N>]
                 --admin-password <PASSWORD>
```

Writes a deterministic site into `DATABASE_URL` for performance tests and
benchmarks. It only writes into an empty database (it runs the migrations itself): one with any
content it did not write (a real site, or a run that did not finish) is
refused. The same arguments always write the same rows: ids, titles, bodies,
dates, authors and tags all come from the seed and the row number. It writes:

- members `gen_user_1` to `gen_user_<users>` (default 1000) with addresses
  under `example.invalid`;
- an administrator, `gen_admin`;
- `--tags` terms in the `tags` vocabulary (default 500, an even number, slugs
  `topic-<n>`), two to a post;
- `--items` published blog posts with one revision each;
- `--comments` comments, spread over the newest posts first (default one per
  post);
- `--media` media items (default 0) of the five default media types, six
  images in ten and one each of document, video, audio and remote video,
  each with one revision. Each item of a file source owns one file row; no
  file is written to storage. Images are published with alt text, except one
  in ten published as decorative without it and one in ten unpublished
  without it. It needs `trovato_media` installed and enabled.
- `--menu-links` menu link items (default 0) in the `main` menu, each with one
  revision. Pages draw them.
- `--tiles` tile items (default 0), one of each of the eight tile types in
  turn (`basic`, `menu`, `gather_query`, `language_switcher`, `user_login`,
  `search_form`, `section_menu`, `chat`), each published on Live with one
  revision. Pages do not draw them yet: no placement names them.

It then sets the front page to `/blog` and analyses the tables. Every
generated account has the `--admin-password` password, at least 12 characters.
There is no default, so no generated site has a known administrator login. The
password hash is salted, so it differs between two runs with the same
arguments, as do the ids and times of the security events. Every generated
account, `gen_admin` included, is recorded in the security log as an
`account.created` event with `path` `generate`, written in the transaction
that writes the accounts.

The work is done in Postgres: one `INSERT ... SELECT ... FROM generate_series`
statement per `--batch` rows (default 20,000), `--parallel` statements at a
time (default 16). Running it again with the same site arguments does nothing,
whatever `--batch` and `--parallel` say. Running it with different ones on a
generated database is refused.

Comment text is not added to search. `--items 20000000`, with the default
20,000,000 comments, takes about half an hour on a Mac Studio.

`trovato_blog` must be on the plugin path: the posts are its `blog` type.
`--demo` refuses every size option, `--media`, `--menu-links` and `--tiles`
included.

### Demo content

```
trovato generate --demo themes --admin-password <PASSWORD>
```

Writes the five demo sites the theme screenshots and accessibility checks
read, under the same rules: an empty database only, nothing written when the
same demo is already there. Run it from a checkout: the text and photos are
read from `assets/demo/` (`themes.toml`, the photos, and `SOURCES.md` saying
where each photo came from). Each site answers at `<name>.demo.test`, so point
those names at the server (a hosts file entry, or Chromium's
`--host-resolver-rules`) and set `TENANT_RESOLUTION_METHOD=host`:

- `sailing.demo.test`, a sailing log: places, conditions, positions, wide
  photos, a post with no photo and one in Greek;
- `family.demo.test`, a family journal: two authors with avatars, 32 long
  posts over three years, an Italian post, a comment thread six deep;
- `kernel.demo.test`, kernel news: code, a `diff` block, mail quoted three
  levels deep and a 40 comment thread;
- `photos.demo.test`, photography: 24 photo posts, eight each wide, tall and
  square;
- `magazine.demo.test`, a magazine: three authors, four categories and one
  sticky lead.

The posts are `demo_post` items, a type only the demo creates, holding the
fields themes read (`field_image`, `field_place`, `field_conditions` at most
60 characters, `field_position` as a validated `latitude, longitude`). Every
author and `demo_admin`, a network administrator, sign in with the given
password.

## `trovato item delete`

```
trovato item delete <id>...
```

Deletes each item named, through the same `ItemService::delete` the admin
delete button calls: the item goes with its revisions, comments, URL aliases,
menu links to it and file references, its search index entry is queued for
removal, and `tap_item_delete` fires for every enabled plugin that listens.
Each delete also writes an entry to the site log. Runs as an administrator,
like every other command on this page, and asks for no confirmation, so check
the ids before running it.

One line per id, in the order given: `Item '<id>' deleted.`, or
`Item '<id>' not found.` on stderr. An id that fails does not stop the
others; the command exits nonzero if any id was not deleted.

```sh
$ trovato item delete 0193b0c4-1f2e-7a00-8000-000000000001 0193b0c4-1f2e-7a00-8000-000000000002
Item '0193b0c4-1f2e-7a00-8000-000000000001' deleted.
Item '0193b0c4-1f2e-7a00-8000-000000000002' deleted.
```

Before it exits it tells running servers to drop their cached copies (the
`Items` and `Menus` cache generations, waiting for Redis to answer) and hands
the edge cache purge to any enabled purge plugin. On a hosted network each
item is deleted in the scope of its own site, so the menu links it takes with
it are that site's only.

There is no delete by type or by query. To delete many items, list their ids
here, or give an import file one `delete` record per id
(`docs/design/import.md`, "Delete").

## `trovato item revision-delete`

```
trovato item revision-delete <item> <revision>
```

Deletes one past revision of an item — the same operation the revision
history page's Delete link reaches, through the same `ItemService::delete_revision`
(`docs/admin-permissions.md`, "Revisions"). Runs as an administrator, like
every other command on this page: whoever can run it already has the
database, so it needs no `delete revisions` permission and no confirmation.

The item's current revision is never deleted, here or anywhere else: it is
what the item row points at, and the foreign key from `item.current_revision_id`
to `item_revision.id` refuses the delete even if this check did not. Exits
nonzero, with no row removed, for the current revision, a revision id that is
not this item's, or one that does not exist.

Bumps the `Items` cache generation, the same as any other write to an item or
its revisions, so a running server's cached copy of the item drops.

## `trovato aggregates rebuild`

```
trovato aggregates rebuild [<name>] [--site <machine_name>]
```

Recounts the aggregate store (`item_aggregate`: counts of items kept as the
items change, one row per name, key and scope) from its source. It has three
names. `comments` is the comment items on each item (all of them, and those a
visitor of the item sees). `media_public_uses` is the uses of each media item
that open its file to everybody. `tagged` is the published Live content items
holding each tag, which moves with the tag index (`item_tag_index`, the ordered copy a tag page reads
by cursor). Every item write keeps both exact in its own transaction, so this
is for after the upgrade that adds them (they start empty), after a rollback
and upgrade again, after a type's field definitions change which fields hold
tags, and for repair.

For `comments` it walks the items that have comments, or a count of them, by
id and recounts each as below.

For `tagged` it first rewrites the tag index from the items' fields, 1,000
items per transaction with the batch's rows locked, then walks the tags by
id and recounts each in its own short transaction: it locks the count's row,
counts the tag's index rows, and writes the count. A save that moves the
count meanwhile waits for that lock or is already in the count, so nothing is
lost or counted twice: it runs on a live site, and a second run changes
nothing. Without a name it rebuilds every name; without `--site`, every site,
and it then deletes the counts of tags and items that no longer exist.

For `media_public_uses` it walks the media items the same way, marks the rows
of the reference index that open a file to everybody, and writes how many there
are. Until it has run after the upgrade that adds the name, files are served by
the longer check, never wrongly.

It prints:

```
Indexed the tags of 1204 items.
Recounted 5 keys of 'comments'.
Recounted 37 keys of 'tagged'.
```

A failure stops the run with a nonzero exit; what was rebuilt before it stays
written, and running it again starts over.

## `trovato references rebuild`

```
trovato references rebuild [--site <machine_name>]
```

Rewrites the item reference index (`item_reference`: one row per item that
references another, per field and per stage) from the items themselves:
each item's own fields, and each open stage revision of it. Every item
write keeps the index exact in its own transaction, so this is for after
the upgrade that adds the index (it starts empty), after a rollback and
upgrade again, after a type's field definitions change which fields name
items, and for repair.

It walks each site's items by id, 1,000 per transaction, each item's row
locked while its references are written, so it runs on a live site beside
editors' saves, and a second run writes nothing new. Without `--site` it
rebuilds every site, the main site first, each with its own types'
field definitions. It prints one line per site:

```
Rebuilt the references of 1204 items on 'default': 377 references.
```

A failure stops the run with a nonzero exit; the batches before it stay
written, and running it again starts over.

## `trovato stage`

```
trovato stage list
trovato stage review <stage> [--json] [--overwrite <entity>]... [--cancel-on-conflict]
trovato stage publish <stage> --fingerprint <hex> [--overwrite <entity>]... [--cancel-on-conflict] [--json]
trovato stage discard <stage> <entity>
trovato stage publishes <stage> [--id <record>]
```

`<stage>` is a machine name or UUID. Every subcommand calls `StageService`
as the administrator, like every other command on this page
(`docs/design/stage-workflow.md`, section 10).

- `list` prints each stage's machine name, id, label and whether it has
  changes (an item, config, a URL alias, a menu link or a deletion).
- `review` prints what publishing the stage would change, grouped as items,
  URL aliases, menu links and deletions (each with the Live aliases and menu
  links it removes), then each conflict with what Skip keeps and what
  Overwrite loses, what is held back and why, and the fingerprint. It writes
  nothing. Every conflict is skipped unless named with `--overwrite`
  (`type:id`, as the review prints it); `--cancel-on-conflict` plans to
  publish nothing if there is any conflict. `--json` prints the
  `StageReview`.
- `publish` publishes the stage exactly as the review with the same plan
  showed it: give the `--overwrite` and `--cancel-on-conflict` the review
  was given. When the stage or Live
  changed since that review, nothing is written: it prints the new review
  and exits nonzero. On success it prints the counts and the publish record
  id.
- `discard` removes one entry from the stage: `item:<id>` (with the stage's
  aliases and menu links to it), `url_alias:<id>` or `url_alias:<path>`,
  `menu_link:<id>`, or `deletion:<type>:<id>`. Live is never touched: a
  staged menu link that a link not on the stage hangs under is refused.
- `publishes` lists the stage's publish records, newest first; `--id` prints
  one in full as JSON. A record outlives its stage: name a deleted stage by
  its UUID.

Log lines from `trovato stage` go to stderr, so stdout is only the output
above.

## `trovato config import --dry-run`

```
trovato config import [<dir>] --dry-run [--site <machine_name>]
```

Runs every check an import runs and writes nothing. Besides the count of
entities per type, it lists, under "Changes to item types", each change the
import would make to an item type it names, one per line:

```
Changes to item types:
  event: label "Event" becomes "Meetup"
  event: field venue, constraint max_length 120 becomes 80
  event: field venue, required false becomes true
  event: rules (none) becomes [{"at_least_one":["title","body"]}]
  event: field order venue, starts becomes starts, venue
  event: field notes removed (no item holds a value)
  event: field room added
```

The file is the truth for what it names: an import replaces the type's label,
description, title settings, kind, rules and fields (and their order) with
the file's, so an edit made in the admin since the export is replaced; the
dry run lists each of these that would change. A field the database has and
the file lacks is removed only when no item holds a value in it: a value of
the live item, of a stage's open revision of it, or of one of its
translations (the title it has of a link too) counts, one of a removed
translation does not, and a value the kernel judges empty (blank text, an
empty list, a long text with no text) does not. Otherwise the import (and the
dry run) fails before writing anything, naming the type, the field and how
many items hold it, and the exit code is 1: keep the field in the file, or
empty it on those items first. The type's own write checks again with its
items locked, so a value saved while the import runs keeps its field; that
refusal names the type, which is then not written, while the files before it
in the import stay written. A plugin's record of what it last declared is
never in a file and is kept through an import.

## `trovato config export` and `import` with `--site`

```
trovato config export [<dir>] [--clean] --site <machine_name>
trovato config import [<dir>] [--dry-run] --site <machine_name>
```

In `host` mode, `--site` runs the whole command in the named site, as a
request on the site's own host runs: an import writes every row to that
site (its own item types, gathers, text formats, categories, tags, aliases,
menu links, tiles, files, items, translations, its own settings, and the
rows of a plugin config table that has `tenant_id`), and an export writes
that site's own rows only, never another site's, nor a shipped item type or gather
the site has not changed, nor a format it merely inherits. A name no site has, and the
main site's (`default`, whose config the commands without the
flag handle), are refused before anything is written. An import into a
site runs no plugin migrations and resolves no `env:` value.

- A file the site cannot hold is skipped, with one warning naming it and
  why, and counted as `skipped` in the summary: a `plugin_status` file (a
  site's plugins are enabled with `trovato site plugin enable`), a `role`
  (a site's own roles are made with `trovato site role add`), a `language`,
  `stage` or `vote_kind` file (the network's), a `variable` that is not one of a site's own settings, and
  the rows of a plugin table with no `tenant_id`. An `env:` value is never
  resolved for a site.
- A site's own settings are `site_name`, `site_slogan`, `site_mail`,
  `site_front_page`, `llms_txt`, its theme choice and theme settings, and every `plugin.<plugin>.<key>`
  variable of a plugin the site runs (enabled on the network and on the
  site). A variable of a plugin the site does not run is skipped with a
  warning naming the plugin; enable the plugin on the site first. A
  plugin's secret (a token or key) stays the network's either way. Every
  other variable (`user_registration`, `cron_interval_secs` and the rest) is the network's and skipped. An export writes the same
  settings, so it imports back unchanged.
- A category is the site's own, whatever other sites have of its name. The
  category `stages` holds the main site's workflow stages: a file that changes it is
  skipped with a warning, and an export leaves it out.
- A category's file has a line `tag_type` when the type of its tags is not `tag`, and
  only then. The import gives the category that type, and fails before anything is
  written, in a dry run too, when the site has no such tag type, or when the site's
  category has tags of another type. An export holds no tag type itself: give the site
  the type first, with `trovato site adopt-template <machine_name> item_type <type>`
  when it is the main site's. A file without the line leaves the type of a category
  that exists as it is, and means `tag` for a new one. So it is without `--site` too,
  where the main site also takes a tag type that the set itself brings.
- A tag whose slug another tag of the category has when its turn comes (a stored
  one, or one of an earlier file) fails the import before anything is written, naming
  the file and the slug. `--dry-run` finds it too, and so does an import without
  `--site`.
- A tag of a category the site does not have, and the main site has, fails the import
  with the command that gives the site the category:
  `trovato site adopt-template <machine_name> category <id>`.
- A file the network holds exactly as the file says (a built in text
  format, say) is what every site inherits: skipped with a warning, so a
  whole single site export loads.
- Any other file whose id another site or the network already holds (an
  item, an alias, a gather's `query_id`), a
  menu link under another site's link, and a tile whose machine name is
  taken elsewhere fail the import, naming the file, and nothing at all is
  written.
- An entity stored exactly as its file says is left alone and counted as
  `unchanged`, so importing a site's own export, or the same directory a
  second time, reports no change.

Without `--site`:

- **An export is the main site's**, for every kind of content a site stores: item
  types, their search weights and lenses, text formats, categories, tags, gathers, aliases, files, items and their
  translations, menus, menu links, tiles, settings and the rows of a plugin table that
  names a site. What the network has for every site (roles, languages, stages, plugins,
  the gathers the code ships) is in it too. A fresh install that has the same plugins
  enabled takes the set. The command then
  prints one line for each other site, with the command that exports it. **To copy a
  whole install, use a database backup**; to have every site as files, export each one
  with `--site` into a folder of its own. With one site the export is everything.
- `--clean` also removes the files an earlier export wrote to the folder for other
  sites.
- An import writes to the main site what is new. A tag stored on another site stays as
  it is, and so does that site's category; only a set from before each site had its
  own categories holds such a tag. One warning for each site says how many there are.
  To change them from files, import a folder that holds only that site's own files
  into the site. Do not give `--site` the whole set: it refuses the main site's tags,
  and copies those of a third site into the one you name. A tag whose parent is
  another site's stops the import before it writes anything, and the dry run too. A
  gather, like an item type, is written as the main site's own, whatever other sites have of
  its id. Any other row stored on another site is changed there, as it always was.

With or without `--site`, an import keeps what it replaces: every item it
creates or changes gets a version in its history, by the `system` account with
the log line `Config import`, and the words it replaced stay as the version
before. An item its file leaves as it is gets none.

The order to move a single site onto a hosted site is in
[`docs/deployment/hosted-tenancy.md`](deployment/hosted-tenancy.md#loading-a-single-site-into-a-hosted-site).

## `trovato import`

```
trovato import <file> [--dry-run] [--in-process] [--site <machine_name>] [--skip-upload-limits]
```

Imports content from another site, keeping each record's id and its created
and changed dates: what a site migration writes instead of SQL. The file is
newline delimited JSON, one record per line, each with a `type`, a caller
chosen `id` (a UUID) and that type's keys; `-` reads stdin. Every record
type in the format is imported: `user`, `file`, `item`, `revision`,
`translation`, `comment`, `alias`, `redirect` and `tile`. A `file` record reads, measures and validates
the file it registers through the site's own file store, so it works the same
on a local directory (`UPLOADS_DIR`) and on an S3 compatible bucket
(`FILE_STORAGE=s3`). The format, every key and every rule
are in [`docs/design/import.md`](design/import.md); a worked example is in
[`docs/migrating-a-site.md`](migrating-a-site.md).

- **One transaction.** Every record is checked as the forms check it and
  written in turn; the file commits only after its last line passed. A
  record that fails is printed as `line <n>: <what is wrong> (nothing was
  imported)`, the command exits nonzero, and nothing from the file is kept.
- **Text formats.** With no `--as`, an item's long text, a comment and a tile
  may be in any text format the site has, `full_html` included, and one the
  site does not have is refused; with `--as <user>`, only the formats that
  user may use (`use <format>`), as in the browser. An import with `--as` runs
  in the command's own process, because a server's import job does not carry
  it.
- **Upsert by id.** A record identical to what is stored writes nothing, so
  running the same file again reports 0 changes. A changed `item` gains one
  revision, dated the record's `changed`. A stored revision is never
  rewritten: a `revision` record whose id is stored with other content fails
  the import. Records absent from the file are left alone.
- **Languages.** A `translation` record brings an item's words in one language,
  and `revision` records that name it bring their history. Words written on the
  site stay in the history of the language, and a `delete` of a translation takes
  the language off the site and keeps its words.
- **No restart.** After a commit that changed anything, every cache kind is
  bumped once, as `trovato cache clear` does, so running servers serve the
  imported content on their next request. The search vectors and the static
  search index queue are kept current by the database's own triggers.
- **Not a form save.** No plugin taps fire (no mail to subscribers, no presave
  rewriting) and no pathauto alias is made.
- **Moderation holds.** A change to an item of a moderated type is a transition
  of the type's workflow: a record that would publish an item the workflow does
  not let be published from where it is fails the import, as does a change to
  an item with a draft waiting. A new item takes a state of its `status`; with
  `--as`, one the person could have moved it to.
- `--dry-run` checks every record and prints what would change, and writes
  nothing.
- **Inside the running server.** When a server is serving the site, the
  command stores the file in the site's file storage as a private upload (no
  route serves it), queues an import job, and waits: the server runs the
  import in its own process, with the plugins and templates it already holds,
  so the import adds only its per record memory to the server instead of a
  second process's startup floor. The command prints `Handed to the running
  server as import job <id>; waiting for it.`, the line it has reached every
  few seconds, then the same result as an import in process, and exits
  nonzero when a line fails. The upload is removed when the job ends; a
  command interrupted after the server has started the job leaves it running
  there, and its upload with it, until it ends. A server
  runs one import at a time, and a site one at a time across every server; a
  further job waits its turn. The command and the server must share the file
  storage (`FILE_STORAGE`, and `UPLOADS_DIR` for a directory).
- **No server running.** The command imports in its own process, as before,
  and prints `No server is running for this site; importing in this process.`
  first. A server is running when one holds the import workers' advisory lock
  in the site's database, so a command pointed at another database never
  hands its file to this site's server.
- **Upload limits.** A `file` record's file is held to the limit an upload by
  its `owner_id` would meet: the owner's role limits or the site wide limit,
  capped by the limit of the file's type group and by the ceiling
  (`UPLOAD_MAX_FILE_SIZE`; see `/admin/config/media`). A file over it is
  refused on its own: the summary prints `Refused line <n>: ...` naming the
  size and the limit, the rest of the file is imported as usual, and the
  command exits nonzero so a script does not read a partial import as a clean
  one. `--skip-upload-limits` registers such a file anyway and prints a
  `Warning:` line for each; the files are already in the store, so the limit
  only decides whether they are registered. The flag runs the import in the
  command's own process, as `--in-process` does, because a server's import job
  does not carry it.
- `--in-process` imports in the command's own process even when a server is
  running (an offline load, a fresh install). The database ends the same
  either way.
- `--site <machine_name>` imports into that site of a hosted network rather
  than the main site: every row is read and written in that site
  only, a record naming another site's id fails, and `user` records create,
  update and delete that site's own accounts (an id held by another site fails
  naming it); `item`, `revision`, `translation` and `comment` records name authors among them.
  One file loads a whole site: its content, its authors and its people.
- A job whose server stops while it runs is rolled back with that server's
  connection, marked failed when next seen by any server or waiting command,
  and never run again by itself; run the command again.

Runs as the operator, like every command on this page; no web route, API or
plugin host function can choose an id or a date, and no plugin may read or
write the job table (`import_job` is a protected table).

```
$ trovato import site.ndjson
Imported 150 records from site.ndjson:
  item: 50 created, 0 updated, 0 unchanged
  revision: 100 created, 0 updated, 0 unchanged
150 change(s).
Running servers have dropped their cached copies; the next request reads the database.
```

## `trovato files migrate-to-s3`

```
trovato files migrate-to-s3 [--from <dir>] [--parallel <n>]
```

Copies every file under the uploads directory (`UPLOADS_DIR`, or `--from`) into
the S3 bucket the settings name (`FILE_STORAGE=s3`, `S3_BUCKET`, and `S3_REGION`
or `S3_ENDPOINT`), under the same key, `--parallel` at a time (default 16). It
never connects to the database, though `DATABASE_URL` must be set, as for
every command. The design is in
[`docs/design/production-hosting.md`](design/production-hosting.md), decision 5.

- **Same URIs.** A file's URI is `local://<key>` with either store, so nothing
  in the database changes.
- **Procedure.** Stop writes first: scale every server to zero and stop
  anything calling `/cron` (maintenance mode is not enough: administrators and
  cron still delete files). Readers behind a CDN keep being served from its
  cache. Run the command into an empty bucket or prefix, then set `FILE_STORAGE=s3` on
  every server and start them. A warm-up run while the site is live is safe
  only if no file is deleted before the final run: a file deleted after a run
  stays in the bucket with no record, and is then served to anyone as an
  unmanaged file. Never run it after the switch.
- **Checked.** Each copy is read back from the bucket and compared with the
  local file by SHA-256; a mismatch is a failure.
- **Resumable.** A file the bucket already holds with the same SHA-256 is
  skipped and counted as already there, so an interrupted run, or one that
  failed on some files, is finished by running it again (while writes are
  still stopped). A file the bucket holds with other bytes is copied again.
  Every check downloads the object to compare, so a rerun over a large bucket
  takes as long as reading it back.
- **Nothing deleted.** Neither side loses a file. Switching back to
  `FILE_STORAGE=local` is safe only before any file is uploaded or deleted on
  the bucket. After that the directory still holds files deleted since, which
  would be served to anyone as unmanaged files, and lacks the new uploads: past
  that point the way back is a copy from the bucket, not the old directory, so
  move the directory out of `UPLOADS_DIR`.
- **Skipped:** symbolic links (one could name a file outside the directory;
  each directory on a file's path is opened without following one, so a link
  swapped in during the run is refused too) and Trovato's own write-check and
  temporary files.
- **Reported, not copied:** a file whose name is not UTF-8 (a key is text,
  and a guessed spelling could be another file's name): rename it and run
  again.
- **Output:** after its log lines, one summary line, `<total> files under <dir>: <n> copied, <n> already in
  s3://<bucket>[/<prefix>], <n> failed`, after a `failed: <key>: <reason>` line
  per failed file. Exits nonzero when any file failed.

## `trovato drupal extract`

```
trovato drupal extract --source <postgres url> --out <dir> [--site-key <key>]
```

Reads a Drupal 10 or 11 site's content types, fields, vocabularies, roles and
text formats from its `config` table and writes `<dir>/config/`, which
`trovato config import <dir>/config` accepts, plus `<dir>/report.json` and
`<dir>/report.md` listing everything that was not mapped, with counts. The
source database is only read (every session is read only), and `DATABASE_URL`
is never touched. Ids are derived from `--site-key` (default: the source
database name), so a rerun writes identical files. What maps to what is in
[`docs/design/drupal-migrator.md`](design/drupal-migrator.md).

## `trovato domain check`

```sh
trovato domain check --site-url <new url> [--rp-id <id>] [--related-origins <a,b>]
```

Before a domain move: how many passkeys would stop working under the given
`SITE_URL`, `WEBAUTHN_RP_ID` and `WEBAUTHN_RELATED_ORIGINS`, and which active
accounts, by username, would have no password and no usable passkey. Read only;
exit code 1 when that list is not empty. See
[changing the domain](operations/changing-domain.md).

It also prints whether the old host is in `SITE_URL_ALIASES` and the stored link
counts a rewrite would change.

## `trovato domain rewrite-links`

```sh
trovato domain rewrite-links --from <old origin> --to <new origin> [--apply]
```

After a domain move: counts, per table and column, the stored rows that hold a
link to the old origin (either scheme, host boundary respected) with up to 10
examples. Without `--apply` nothing changes. `--apply` rewrites them in one
transaction, item fields as a new revision logged `Domain move: <old> to <new>`,
and drops the affected caches. A translation that was up to date with its item stays
so: it gets a revision too when the item's text changed. A draft that waits beside
published words is rewritten too and goes on waiting; when only the draft holds a link,
it is counted, and what visitors read gets no revision. See [changing the domain](operations/changing-domain.md).
