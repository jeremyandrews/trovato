# Recipe: Part 2: Ritrovo arrives

> **Synced with:** `docs/tutorial/part-02-ritrovo-importer.md`
> **Sync hash:** 38d97eef
> **Last verified:** 2026-11-29
>
> Before you start, run `docs/tutorial/recipes/sync-check.sh` to check that this recipe matches the current tutorial.

---

## Prerequisites

- Part 1 finished: containers `ritrovo-postgres`, `ritrovo-redis` and `ritrovo-kernel` on network `ritrovo`, admin `admin` / `ritrovo-tutorial-pw`, the `conference` type and three conferences.
- A Rust toolchain from [rustup](https://rustup.rs).
- Kernel image `ghcr.io/jeremyandrews/trovato:nightly-cad74d6`; Ritrovo `jeremyandrews/ritrovo` at `f48b9a10ea42b81746d2665500c578d8345ec7a1`.
- Run every command after Step 1's `cd ritrovo` from inside `ritrovo/`.

---

## Step 1: Get Ritrovo and build it

`[CLI]`

```bash
git clone https://github.com/jeremyandrews/ritrovo.git
cd ritrovo
git checkout f48b9a10ea42b81746d2665500c578d8345ec7a1
cargo build --target wasm32-wasip1 --release
```

rustup installs the compiler and the `wasm32-wasip1` target named in `rust-toolchain.toml` on the first build.

`[CLI]`

```bash
scripts/assemble-overlay.sh
```

**Verify:**

```text
  ritrovo_access
  ritrovo_cfp
  ritrovo_forms
  ritrovo_importer
  ritrovo_notify
  ritrovo_translate
assembled 6 plugins into /home/you/ritrovo/overlay/plugins
```

(The path is your checkout's.) `overlay/plugins/ritrovo_importer/` holds `ritrovo_importer.wasm`, `ritrovo_importer.info.toml` and a `migrations/` folder. Rerun the script after every `cargo build`.

---

## Step 2: Read a plugin's manifest

`[CLI]` Open `plugins/ritrovo_importer/ritrovo_importer.info.toml`.

**Verify:** The file matches the part's listing, including `version = "1.6.0"`, `api_version = "0.106"`, `default_enabled = false`, the seven taps under `[taps]` (`tap_install`, `tap_perm`, `tap_menu`, `tap_api`, `tap_cron`, `tap_queue_info`, `tap_queue_worker`), four files under `[migrations]`, and under `[capabilities]`:

```toml
host_interfaces = ["db", "http", "logging", "queue", "user-api"]
user_directory = true
raw_sql = true
```

---

## Step 3: Point the kernel at Ritrovo

`[CLI]` From inside `ritrovo/`:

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

Wait for `/health`, then list the plugins:

```bash
curl -s http://localhost:3000/health
docker exec ritrovo-kernel ./trovato plugin list
```

**Verify:** The list has all six Ritrovo plugins among the kernel's own, each `disabled`. The list is not sorted, so the order changes from run to run:

```text
ritrovo_access       1.2.0        disabled       no            0
ritrovo_forms        0.3.0        disabled       no            2
ritrovo_translate    2.0.0        disabled       no            1
ritrovo_importer     1.6.0        disabled       no            4
ritrovo_cfp          1.2.0        disabled       no            0
ritrovo_notify       1.2.0        disabled       no            1
```

---

## Step 4: Configuration as files

### 4.1 Dry run (expected to fail)

`[CLI]`

```bash
docker exec ritrovo-kernel ./trovato config import /ritrovo/demo/config --dry-run
```

**Verify:** It fails with:

```text
Error: config import failed: 1 file(s) did not validate, nothing was written
  role.00000000-0000-0000-0000-000000000002.yml: unknown permission 'manage own subscriptions': it is not one the kernel defines and no role in this database holds it. The likely cause is a plugin that declares it not being enabled yet, since the kernel cannot enumerate a plugin's permissions; otherwise it is a typo.
```

### 4.2 Enable ritrovo_notify and restart

`[CLI]`

```bash
docker exec ritrovo-kernel ./trovato plugin enable ritrovo_notify
docker restart ritrovo-kernel
```

**Verify:** The command line prints:

```text
Plugin 'ritrovo_notify' enabled.
Note: if the server is running, restart it for CLI changes to take effect.
```

### 4.3 Dry run, then import

`[CLI]`

```bash
docker exec ritrovo-kernel ./trovato config import /ritrovo/demo/config --dry-run
docker exec ritrovo-kernel ./trovato config import /ritrovo/demo/config
```

**Verify:** The dry run prints `Would import 115 config entities` and the same twelve counts. The import prints:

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

Your three conferences keep their values, and `/conferences` now points at `ritrovo.upcoming_conferences`.

---

## Step 5: Turn on the rest

`[CLI]`

```bash
for p in ritrovo_importer ritrovo_access ritrovo_cfp ritrovo_forms \
         ritrovo_translate trovato_search trovato_ai; do
  docker exec ritrovo-kernel ./trovato plugin enable "$p"
done

docker exec ritrovo-kernel ./trovato config import /ritrovo/demo/config/seed-content
docker exec ritrovo-kernel ./trovato config import /ritrovo/demo/config/seed-italian
docker restart ritrovo-kernel
```

**Verify:** Each command succeeds. The importer's `tap_install` runs on this restart. Step 6 checks the result.

---

## Step 6: Watch it land

### 6.1 Count conferences and queued jobs

`[UI]` Reload both every half minute: `/admin/content` filtered by type **Conference** (Step 7.1), and `/admin/config/importer` (Step 6.4) for **Jobs waiting in the import queue**.

**Verify:** The conference count climbs and the queue empties. In the test run the queue peaked at 161 jobs and was empty 1 minute 43 seconds after the restart, with 5,689 conferences. Your count differs a little.

### 6.2 The cron report

`[UI]` Sign in as `admin` and open **Reports > Cron** (`/admin/reports/cron`).

**Verify:** The last run lists `tap_cron:ritrovo_importer` and `tap_queue_worker` among its tasks, and the **Built-in scheduler** panel says:

> On: this server calls cron on its own every 30 seconds, with no external caller needed.
>
> Set by the CRON_INTERVAL_SECS environment variable, which overrides the site setting. Change or unset it and restart to change this.

### 6.3 The plugin list

`[UI]` Open **Extend > Plugins** (`/admin/plugins`).

**Verify:** All six Ritrovo plugins carry a **raw SQL** badge, as do `trovato_ai`, `trovato_book`, `trovato_scheduled_publishing`, `trovato_search` and `trovato_series`. A note above the table says 11 plugins hold `raw_sql`.

### 6.4 The importer's screens

`[UI]` Open `/admin/content/conferences`, then `/admin/config/importer`.

**Verify:** The first lists imported conferences, newest start date first, with the source id. The second shows **Last import run** (a Unix timestamp), **Topics per cron cycle**, **Next topics**, **Cached ETags**, **Feeds with no topic term** (confs.tech topics with no term in Ritrovo's category, whose conferences arrive with no topic), and **Jobs waiting in the import queue**, which reaches 0 when the import is done. Ignore its note "There is no internal scheduler".

### 6.5 The topics category

`[UI]` Open **Structure > Categories > Conference Topics**.

**Verify:** 44 terms in a tree, such as *Languages > Systems > Rust*.

---

## Step 7: Where it all went

### 7.1 The content list

`[UI]` Open `/admin/content` and filter by type **Conference**.

**Verify:** Thousands of rows.

### 7.2 Count by stage

`[UI]` Open **Structure > Stages** (`/admin/structure/stages`).

**Verify:** Each stage lists what references it, items among them, counting every item on the site rather than conferences alone. In the test run:

```text
Curated: 6 items
Live: 38 items
Legal review: nothing
Incoming: 5645 items
```

`[CLI]`

```bash
docker logs ritrovo-kernel 2>&1 | grep 'demo seed'
```

**Verify:** `ritrovo_access` moved the soonest upcoming conferences to Live and the next ones to Curated, about three to one, up to 60 and 20. In the test run the line's message was `demo seed: published 20, curated 6, of 26 upcoming`.

### 7.3 The public listing

`[UI]` Click **Logout** at the top of a public page, or open a private window, and visit `/conferences`.

**Verify:** Only upcoming Live conferences, with a filter form at the top: **Topic** is the category tree, **Country** suggests every country in the data as you type, and **Online Only** and **Language** narrow the list further.
