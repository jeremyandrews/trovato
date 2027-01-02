# Part 2: Ritrovo arrives

In Part 1 you typed in three conferences. Now about five and a half thousand
more arrive on their own, from the public
[confs.tech](https://github.com/tech-conferences/conference-data) data set, and
the site keeps refreshing them without you. You also replace the content
type, gather and alias you built by hand with Ritrovo's real ones, from files.

To do that you build Ritrovo's plugins from source and point the kernel at them.
A plugin is a WebAssembly file plus a manifest that says what it may touch. The
kernel loads it at start, and the plugin adds pages, scheduled work and rules to
the site without any change to the kernel.

| | |
| :- | :- |
| You need | Part 1 finished, and a Rust toolchain from [rustup](https://rustup.rs) |
| Kernel | `ghcr.io/jeremyandrews/trovato:nightly-cad74d6` |
| Ritrovo | `jeremyandrews/ritrovo` at `f48b9a10ea42b81746d2665500c578d8345ec7a1` |
| Time | about 20 minutes, two of them waiting for the import |

## Step 1: Get Ritrovo and build it

Clone Ritrovo at the commit this tutorial was written against, and build its six
plugins:

```bash
git clone https://github.com/jeremyandrews/ritrovo.git
cd ritrovo
git checkout f48b9a10ea42b81746d2665500c578d8345ec7a1
cargo build --target wasm32-wasip1 --release
```

Run every later command in this part from inside `ritrovo/`.

`rust-toolchain.toml` in the repository names the compiler and the
`wasm32-wasip1` target, so rustup installs both the first time you build. On the
machine this was tested on, a build with an empty cargo cache took 22 seconds
after the toolchain was in place.

`cargo build` writes every plugin into one flat directory. The kernel wants one
directory per plugin, with the compiled file and its manifest side by side.
Ritrovo's script copies them into that shape:

```bash
scripts/assemble-overlay.sh
```

```text
  ritrovo_access
  ritrovo_cfp
  ritrovo_forms
  ritrovo_importer
  ritrovo_notify
  ritrovo_translate
assembled 6 plugins into /home/you/ritrovo/overlay/plugins
```

`overlay/plugins/ritrovo_importer/` now holds `ritrovo_importer.wasm`,
`ritrovo_importer.info.toml` and a `migrations/` folder. The overlay is build
output: git ignores it, and you rebuild it after every `cargo build`.

## Step 2: Read a plugin's manifest

Open `plugins/ritrovo_importer/ritrovo_importer.info.toml`. This is the file the
kernel reads before it runs any of the plugin's code:

```toml
name = "ritrovo_importer"
description = "Import tech conferences from confs.tech into Trovato"
version = "1.6.0"
api_version = "0.106"
default_enabled = false
dependencies = []

[taps]
implements = [
    "tap_install",
    "tap_perm",
    "tap_menu",
    # Serves the two admin screens tap_menu registers. Without this the kernel
    # has no export to dispatch to and both paths 404, however the entries are
    # declared.
    "tap_api",
    "tap_cron",
    "tap_queue_info",
    "tap_queue_worker",
]
weight = 0

[migrations]
files = [
    "migrations/001_create_ritrovo_state.sql",
    "migrations/002_dedup_conferences.sql",
    "migrations/003_remove_conferences_alias.sql",
    "migrations/004_restore_blanked_source_ids.sql",
]

# Declared plugin capabilities (WASM-1, deny-unless-declared). The Trovato
# kernel builds this plugin's WASM linker from host_interfaces — it receives
# exactly the host interfaces named here (plus baseline WASI). Derived from
# the compiled .wasm import section.
[capabilities]
host_interfaces = ["db", "http", "logging", "queue", "user-api"]

# `user-api` with the user directory, for one thing: the recent-comments tile
# names each comment's author, and `users` is a table no plugin may read.
user_directory = true

# Uses the raw-SQL host functions (query-raw/execute-raw). WASM-2 field
# (declared now, enforced later); inert under WASM-1.
raw_sql = true
```

- **`api_version`** is the kernel API the plugin was built for. A kernel loads
  a plugin built for its own API or an older minor version of it, and refuses
  one built for a newer kernel.
- **`default_enabled = false`** means the kernel finds the plugin but leaves it
  off until you turn it on.
- **`[taps]`** lists the moments the plugin wants to be called. A tap is a
  function the kernel calls by name. The importer's are:
  - `tap_install` runs once, on the first start after you enable the plugin.
    The importer uses it to queue every conference since 2015.
  - `tap_cron` runs on the kernel's schedule. Once a day, the importer fetches
    the current and next year for the next five topics, and skips files that
    have not changed since the last fetch.
  - `tap_queue_info` and `tap_queue_worker` declare a work queue and process one
    job from it: up to 50 conferences of one topic and year, checked and
    written.
  - `tap_perm`, `tap_menu` and `tap_api` add the importer's permissions (the
    conference permissions and `administer conference import`), two admin
    screens and two JSON endpoints, and the code that answers them.
- **`[migrations]`** are SQL files the kernel runs, once each, when the plugin
  is enabled. The importer's first one creates a table for its own state.
- **`[capabilities]`** is what the plugin may reach. The kernel hands it
  exactly the host interfaces listed, and nothing else: here the database, the
  network, logging, the queue and the user directory.
- **`raw_sql = true`** grants the plugin SQL that the kernel does not compile.
  Such SQL can read any table outside the kernel's protected set, with no
  viewer, stage or language applied. The importer uses it to insert each
  conference from its queue worker, to rewrite the five data tiles on every
  cron run (Part 3), and to write each conference's topic names for search
  (Part 9). [Part 10](part-10-best-practices.md#plugins) says why the inserts
  are SQL. Grant it only to code you trust with all of your content.

The comment above `raw_sql` is out of date: this kernel refuses raw SQL to a
plugin that does not declare it, and **Extend > Plugins** (`/admin/plugins`)
marks every plugin that holds the grant, as you see in Step 6.
[`plugin-capabilities.md`](../plugin-capabilities.md) explains every field of
the `[capabilities]` table.

The code behind these taps is `plugins/ritrovo_importer/src/lib.rs`. You do not
need to read it to follow the tutorial. When you want to write a plugin of your
own, start with [`plugin-development.md`](../plugin-development.md).

## Step 3: Point the kernel at Ritrovo

The kernel finds plugins, templates and static files through three search
paths. Each is a list of directories separated by colons, and when two
directories hold a file of the same name, the later one wins. You append
Ritrovo's directories after the image's own. Ritrovo adds its own files, and
where it has a file of the same name, such as `page.html`, its copy is the one
used. You change nothing inside the image.

A container's settings are fixed when it is created, so remove the kernel
container and create it again. Your content lives in Postgres and survives:

```bash
docker rm -f ritrovo-kernel

docker run --rm -v ritrovo-index:/index -v ritrovo-uploads:/uploads alpine \
  chown -R 10001:10001 /index /uploads

docker run -d --name ritrovo-kernel --network ritrovo -p 3000:3000 \
  -e DATABASE_URL=postgres://trovato:trovato@ritrovo-postgres:5432/ritrovo \
  -e REDIS_URL=redis://ritrovo-redis:6379/0 \
  -e CRON_KEY=tutorial-cron-key \
  -e COOKIE_SECURE=never \
  -e CRON_INTERVAL_SECS=30 \
  -e PLUGINS_DIR=/app/plugins:/ritrovo/overlay/plugins \
  -e PLUGIN_OVERRIDES=ritrovo_importer \
  -e TEMPLATES_DIR=/app/templates:/ritrovo/docs/tutorial/templates \
  -e STATIC_DIR=/var/lib/ritrovo/index:/app/static:/ritrovo/docs/tutorial/static \
  -e UPLOADS_DIR=/var/lib/ritrovo/uploads \
  -v "$PWD":/ritrovo:ro \
  -v ritrovo-index:/var/lib/ritrovo/index \
  -v ritrovo-uploads:/var/lib/ritrovo/uploads \
  ghcr.io/jeremyandrews/trovato:nightly-cad74d6
```

The first command makes the two volumes and gives them to user 10001, the user a
newer image runs as. The image named here runs as root and does not mind.

The new settings:

- `-v "$PWD":/ritrovo:ro` mounts your Ritrovo checkout into the container,
  read-only, at `/ritrovo`.
- `PLUGINS_DIR` and `TEMPLATES_DIR` add Ritrovo's plugins and templates after
  the kernel's.
- `PLUGIN_OVERRIDES=ritrovo_importer` lets the importer load from Ritrovo's
  directory. The kernel gives that name access to content tables other plugins
  do not have, so by itself it loads only from the kernel's own directory. A
  release from before the setting ignores it.
- `STATIC_DIR` is the one list whose order is not "kernel first, Ritrovo last".
  Its first entry is where the kernel writes the search index it builds, so it
  has to be a writable volume. The other two entries are read-only.
- `UPLOADS_DIR` is where uploaded files go. Both writable paths are named
  volumes, so they outlive the container the way your database does.
- `CRON_INTERVAL_SECS=30` makes the kernel run its scheduled tasks every 30
  seconds instead of every 300, so you can watch the import in minutes. Part 8
  sets it back.

Wait for `/health`, then list the plugins:

```bash
curl -s http://localhost:3000/health
docker exec ritrovo-kernel ./trovato plugin list
```

```text
PLUGIN               VERSION      STATUS         AUTO-ENABLE   MIGRATIONS
-----------------------------------------------------------------------
...
ritrovo_access       1.2.0        disabled       no            0
ritrovo_forms        0.3.0        disabled       no            2
...
ritrovo_translate    2.0.0        disabled       no            1
...
ritrovo_importer     1.6.0        disabled       no            4
...
ritrovo_cfp          1.2.0        disabled       no            0
...
ritrovo_notify       1.2.0        disabled       no            1
...
```

All six Ritrovo plugins are there, among the kernel's own, and all six are
disabled. The list is not sorted, so the order changes from run to run.
`./trovato` is the kernel's command line. It lives in the image at
`/app/trovato`, and `docker exec` runs it inside the container you started, with
the same database settings.

## Step 4: Configuration as files

Ritrovo keeps its whole content model in `demo/config/`, one YAML file per
thing: the `conference` and `speaker` types, the `topics` category and its
terms, the gathers, roles, editorial stages, tiles, menu links, aliases and site
settings. You import the directory as one set.

Try it first with `--dry-run`, which checks every file and writes nothing:

```bash
docker exec ritrovo-kernel ./trovato config import /ritrovo/demo/config --dry-run
```

It fails:

```text
Error: config import failed: 1 file(s) did not validate, nothing was written
  role.00000000-0000-0000-0000-000000000002.yml: unknown permission 'manage own subscriptions': it is not one the kernel defines and no role in this database holds it. The likely cause is a plugin that declares it not being enabled yet, since the kernel cannot enumerate a plugin's permissions; otherwise it is a typo.
```

Ritrovo's role for signed-in users grants
`manage own subscriptions`. That permission belongs to `ritrovo_notify`, which
declares it in its `tap_perm`, and the kernel learns a plugin's permissions only
when it starts with that plugin enabled. Enable it and restart:

```bash
docker exec ritrovo-kernel ./trovato plugin enable ritrovo_notify
docker restart ritrovo-kernel
```

The command line confirms it and prints a reminder:

```text
Plugin 'ritrovo_notify' enabled.
Note: if the server is running, restart it for CLI changes to take effect.
```

A plugin you enable from the command line starts working on the server's next
start. Run the dry run again, then the real import. The dry run now prints
`Would import 115 config entities` and the same twelve counts as below:

```bash
docker exec ritrovo-kernel ./trovato config import /ritrovo/demo/config --dry-run
docker exec ritrovo-kernel ./trovato config import /ritrovo/demo/config
```

```text
Imported 115 config entities (/ritrovo/demo/config)
  category: 1
  gather_query: 9
  item_type: 2
  language: 2
  menu_link: 10
  role: 5
  search_field_config: 7
  stage: 4
  tag: 44
  tile: 9
  url_alias: 10
  variable: 12
Running servers have dropped their cached copies; the next request reads the database.
```

The import took two seconds. It replaced your `conference` type with Ritrovo's,
which has the nine fields you made plus more, and your three conferences kept
every value, because you used the same machine names. Your `/conferences` alias
now points at Ritrovo's gather, `ritrovo.upcoming_conferences`.

The import reads only the files in the directory it is given, not the folders
inside it. Ritrovo's sample content is in two such folders, which you import in
the next step.

## Step 5: Turn on the rest

Enable the other five Ritrovo plugins, and two of the kernel's own that are off
by default: `trovato_search`, which builds the search index, and `trovato_ai`,
which Part 9 uses. Then import the sample content: five pages (among them the
front page), six speakers, and fifteen Italian conferences with their
translations.

```bash
for p in ritrovo_importer ritrovo_access ritrovo_cfp ritrovo_forms \
         ritrovo_translate trovato_search trovato_ai; do
  docker exec ritrovo-kernel ./trovato plugin enable "$p"
done

docker exec ritrovo-kernel ./trovato config import /ritrovo/demo/config/seed-content
docker exec ritrovo-kernel ./trovato config import /ritrovo/demo/config/seed-italian
docker restart ritrovo-kernel
```

The importer's `tap_install` runs on this restart and looks up the terms of the
`topics` category to tag each conference by topic. That is why the configuration
came first: without the category, every imported conference would have no
topics.

## Step 6: Watch it land

On the restart, `tap_install` starts queuing the history in batches of up to 50
conferences: 265 batches over 12 years in the test run, in about a minute. The
kernel's built-in scheduler works through the queue at the same time, 100 jobs
every 30 seconds.
Watch the conferences land and the jobs still waiting, both on admin pages,
with no need to look at the database: `/admin/content` filtered by type
**Conference** counts the conferences (Step 7 shows this screen), and
`/admin/config/importer`, below, counts **Jobs waiting in the import queue**.

Reload both every half minute. In the test run the queue peaked at 161 jobs
and was empty 1 minute 43 seconds after the restart, with 5,689 conferences in
the database. Your count will differ a little, because confs.tech changes every
day.

Sign in as `admin` and open **Reports > Cron** (`/admin/reports/cron`). The last
run lists every task it ran, including `tap_cron:ritrovo_importer` and
`tap_queue_worker`. The **Built-in scheduler** panel says it is on, and that
`CRON_INTERVAL_SECS` sets it:

> On: this server calls cron on its own every 30 seconds, with no external
> caller needed.
>
> Set by the CRON_INTERVAL_SECS environment variable, which overrides the site
> setting. Change or unset it and restart to change this.

![The cron report's last run: every task it ran, the importer's among them](images/part-02/cron-report.png)

Open **Extend > Plugins** (`/admin/plugins`). All six Ritrovo plugins carry a
**raw SQL** badge, as do five of the kernel's own: `trovato_ai`, `trovato_book`,
`trovato_scheduled_publishing`, `trovato_search` and `trovato_series`. A note
above the table says that 11 plugins hold `raw_sql`.

![The plugin list, with the raw SQL badge on the plugins that hold the grant](images/part-02/plugin-list.png)

The importer adds two screens of its own. `/admin/content/conferences` lists
what it imported, newest start date first, with the source id it matches on.
`/admin/config/importer` shows its state:

![The importer's status screen](images/part-02/importer-status.png)

- **Last import run** is a Unix timestamp. The importer fetches again once
  86,400 seconds (a day) have passed.
- **Topics per cron cycle** and **Next topics**: once a day the importer fetches
  the next five of confs.tech's 25 topics (this year and next), so every topic
  is fetched again every five days.
- **Cached ETags**: one per file already fetched. A file that has not changed
  since is skipped.
- **Feeds with no topic term** names the confs.tech topics that have no term in
  Ritrovo's category. Their conferences arrive with no topic.
- **Jobs waiting in the import queue** reaches 0 when the import is done.

The note at the bottom of the screen, "There is no internal scheduler", was
written before the kernel had one. The cron report is right: the import advances
on its own.

The topics the importer tags with are a category, at **Structure > Categories >
Conference Topics**: 44 terms in a tree, such as *Languages > Systems > Rust*.

## Step 7: Where it all went

Open `/admin/content` and filter by type **Conference**: thousands of rows.

![The content list full of imported conferences](images/part-02/admin-content.png)

Now see them split by editorial stage. Open **Structure > Stages**
(`/admin/structure/stages`): each stage lists what references it, items among
them, counting every item on the site rather than conferences alone. In the
test run:

```text
Curated: 6 items
Live: 38 items
Legal review: nothing
Incoming: 5645 items
```

At this point in the tutorial they are nearly all conferences, for the reason
below.

The importer puts every conference on **Incoming**, a stage the public never
sees. Ritrovo's configuration defines four stages, and only **Live** is public.
So that the site has something to show, `ritrovo_access` moves a few once the
import settles: the soonest upcoming conferences to Live and the next ones to
**Curated**, about three to one, up to 60 and 20. In the test run, with 26
upcoming, that was 20 and 6. It writes the move to the kernel's container log:

```bash
docker logs ritrovo-kernel 2>&1 | grep 'demo seed'
```

The line starts with a time and `INFO`, and its message reads:

```text
demo seed: published 20, curated 6, of 26 upcoming
```

The other Live conferences are your three from Part 1 and the fifteen Italian
ones from the sample content.

Click **Logout** at the top of a public page, or open a private window, and
visit `/conferences`. A visitor sees the
upcoming Live conferences only, with a filter form at the top: **Topic** is the
category tree, **Country** suggests every country in the data as you type, and
**Online Only** and **Language** narrow the list further.

![The public conference list with its topic and country filters](images/part-02/conferences.png)

Thousands of conferences sit unseen on Incoming. Moving them through Curated to
Live, by people with the right role, is Part 4.

> **Do it this way.** Keep configuration in files and import the whole set, dry
> run first ([Part 10: configuration](part-10-best-practices.md#configuration)).
> Enable a plugin, then restart, before you import anything that names its
> permissions ([roles](part-10-best-practices.md#roles)). Grant `raw_sql` only
> to code you would trust with all of your content.

[Part 3](part-03-look-and-feel.md) gives Ritrovo its look, and gives visitors
ways to find a conference near them or on a topic.
