# Recipe: Part 1: Hello, Trovato

> **Synced with:** `docs/tutorial/part-01-hello-trovato.md`
> **Sync hash:** 613e86b1
> **Last verified:** 2026-11-29
>
> Before you start, run `docs/tutorial/recipes/sync-check.sh` to check that this recipe matches the current tutorial.

---

## Prerequisites

- Docker and a web browser.
- Port 3000 free on the host.
- No containers named `ritrovo-postgres`, `ritrovo-redis` or `ritrovo-kernel`, and no Docker network named `ritrovo`.
- Kernel image: `ghcr.io/jeremyandrews/trovato:nightly-cad74d6`. Ritrovo is not needed until Part 2.

---

## Step 1: Run the kernel

### 1.1 Postgres and Redis

`[CLI]`

```bash
docker network create ritrovo

docker run -d --name ritrovo-postgres --network ritrovo \
  -e POSTGRES_USER=trovato -e POSTGRES_PASSWORD=trovato -e POSTGRES_DB=ritrovo \
  -v ritrovo-pg:/var/lib/postgresql/data \
  pgvector/pgvector:pg16

docker run -d --name ritrovo-redis --network ritrovo redis:7-alpine
```

Wait a few seconds for Postgres to create its database before 1.2.

### 1.2 The kernel

`[CLI]`

```bash
docker run -d --name ritrovo-kernel --network ritrovo -p 3000:3000 \
  -e DATABASE_URL=postgres://trovato:trovato@ritrovo-postgres:5432/ritrovo \
  -e REDIS_URL=redis://ritrovo-redis:6379/0 \
  -e CRON_KEY=tutorial-cron-key \
  -e COOKIE_SECURE=never \
  ghcr.io/jeremyandrews/trovato:nightly-cad74d6
```

```bash
curl http://localhost:3000/health
```

**Verify:** `{"status":"healthy"}` within a few seconds. A reset connection or an empty reply means the kernel is still starting: try again. If it never answers, read `docker logs ritrovo-kernel`; if the kernel started before Postgres was ready, run `docker restart ritrovo-kernel`.

### 1.3 The installer

`[UI]` Open <http://localhost:3000>. Every request goes to the installer.

1. **Welcome**: it checks the database, Redis and the migrations. Click **Continue**.
2. **Create Admin Account**: username `admin`, an email address such as `admin@ritrovo.example`, password `ritrovo-tutorial-pw` under **Password** and again under **Confirm Password**. Click **Create Admin Account**.
3. **Site Configuration**: Site Name `Ritrovo`, Site Slogan `Conferences worth the trip`, and a Site Email such as `site@ritrovo.example`. Click **Save and Continue**.
4. **Installation Complete.**

`[UI]` The installer does not sign you in. Go to <http://localhost:3000/user/login> and sign in as `admin` / `ritrovo-tutorial-pw`.

**Verify:** The Welcome screen shows PostgreSQL, Redis and the migrations checked. After sign-in, the dashboard under `/admin` shows recent items, anything waiting for review and whether scheduled tasks are running. Its **Recent errors** panel lists `JWT_SECRET is not configured; OAuth2 disabled`; leave it (Part 8 sets the secret).

---

## Step 2: A content type

### 2.1 Create the type

`[UI]` Go to **Structure > Content types** (`/admin/structure/types`) and click **Add content type**. Fill in:

| Field | Value |
| :- | :- |
| Name | `Conference` |
| Machine name | `conference` |
| Description | `A tech conference or meetup event` |
| Title field label | `Conference Name` |
| Published by default | checked |

Leave the rest as it is. Click **Save content type**.

### 2.2 Add nine fields

`[UI]` Click **Manage fields of Conference** (`/admin/structure/types/conference/fields`). Under **Add a new field**, add each row one at a time: type the label, set the machine name, choose the type, click **Add field**.

| Label | Machine name | Type |
| :- | :- | :- |
| Website URL | `field_url` | Text (plain) |
| Start Date | `field_start_date` | Date |
| End Date | `field_end_date` | Date |
| City | `field_city` | Text (plain) |
| Country | `field_country` | Text (plain) |
| Online | `field_online` | Boolean |
| CFP URL | `field_cfp_url` | Text (plain) |
| CFP End Date | `field_cfp_end_date` | Date |
| Summary | `field_summary` | Text (long) |

For Website URL the form suggests `field_website_url`: change it to `field_url`. The other eight suggestions are right. A machine name and a field's type cannot change once the field exists.

### 2.3 Required and indexed

`[UI]` Click **Edit Start Date**, check **Required** and **Filterable and sortable**, and save. Click **Edit End Date**, check **Required**, and save.

**Verify:** The fields table lists the built-in Title and the nine fields with the machine names above, Start Date required and indexed, End Date required.

---

## Step 3: Three conferences

### 3.1 Create them

`[UI]` Go to **Content > Add content** (`/admin/content/add`) and choose **Conference**. Create three conferences. Leave a field empty where the table has no value, and keep **Published** checked. Click **Save** after each.

| Field | RustConf 2027 | EuroRust 2027 | WasmCon Online 2027 |
| :- | :- | :- | :- |
| Conference Name | `RustConf 2027` | `EuroRust 2027` | `WasmCon Online 2027` |
| Website URL | `https://rustconf.com` | `https://eurorust.eu` | `https://wasmcon.dev` |
| Start Date | 2027-09-08 | 2027-10-14 | 2027-07-21 |
| End Date | 2027-09-10 | 2027-10-15 | 2027-07-22 |
| City | `Portland` | `Paris` | |
| Country | `United States` | `France` | |
| Online | | | checked |
| CFP URL | `https://rustconf.com/cfp` | | |
| CFP End Date | 2027-05-15 | | |
| Summary | `The official Rust conference.` | `Rust in Europe, two days of talks.` | `WebAssembly toolchains, runtimes and the component model.` |

**Verify:** After each save you land on the content list with a message like `Done: Conference RustConf 2027 has been created.`

### 3.2 View one, and read it as JSON

`[UI]` Click a title in the list to open its edit form, then the **View** tab. The address is `/item/{id}`, with a UUID. The page shows each field, most with its label.

`[CLI]` Copy the id from the address bar:

```bash
curl http://localhost:3000/api/v1/item/YOUR-ITEM-ID
```

**Verify:** The JSON has `title`, `status`, `created` and `changed` (Unix timestamps), and the field values under `fields`, keyed by machine name.

---

## Step 4: A gather

### 4.1 Create the gather

`[UI]` Go to **Structure > Gathers** (`/admin/gather`) and click **Create query**.

| Field | Value |
| :- | :- |
| Query ID | `upcoming_conferences` |
| Label | `Upcoming Conferences` |
| Description | `Published conferences, soonest first` |
| Base table | Content |

Click **Add filter** three times and fill in each row:

| Field name | Operator | Value |
| :- | :- | :- |
| `type` | Equals | `conference` |
| `status` | Equals | `1` |
| `fields.field_start_date` | Greater than | `current_date` |

Click **Add sort**: field `fields.field_start_date`, direction Ascending.

Under **Display configuration**:

| Field | Value |
| :- | :- |
| Format | List of items |
| Items per page | `25` |
| Empty text | `No conferences found.` |
| Canonical URL | `/conferences` |

Click **Load preview** to see the rows, then **Create query**.

`[CLI]`

```bash
curl -s -o /dev/null -w '%{http_code} %{redirect_url}\n' http://localhost:3000/gather/upcoming_conferences
```

**Verify:**

```text
301 http://localhost:3000/conferences
```

The redirect lands on a 404 until 4.2.

### 4.2 The alias

`[UI]` Go to **Structure > URL aliases** (`/admin/structure/aliases`), click **Add URL alias**, and fill in:

| Field | Value |
| :- | :- |
| Source path | `/gather/upcoming_conferences` |
| Alias path | `/conferences` |

Click **Create alias**, then open <http://localhost:3000/conferences>.

`[CLI]`

```bash
curl http://localhost:3000/api/v1/query/upcoming_conferences/execute
```

**Verify:** `/conferences` lists WasmCon (July) first, then RustConf (September), then EuroRust (October), each row linking to its item. If the page is empty, check the three filters for a typo in `fields.field_start_date`. The `curl` returns the gather as JSON.

---

## Step 5: Readable addresses

`[UI]` Go to **Structure > URL alias patterns** (`/admin/config/pathauto`). In the Conference row, enter:

```text
conferences/[title]
```

Click **Save configuration**. Click **Regenerate aliases for Conference**, then confirm.

**Verify:** The screen reports `Done: 3 aliases created or updated for 'conference'.`

`[CLI]`

```bash
curl -s -o /dev/null -w '%{http_code}\n' http://localhost:3000/conferences/rustconf-2027
curl -s -o /dev/null -w '%{http_code}\n' http://localhost:3000/conferences/eurorust-2027
curl -s -o /dev/null -w '%{http_code}\n' http://localhost:3000/conferences/wasmcon-online-2027
```

**Verify:** Each prints `200`. `/conferences` shows three conferences, soonest first, each linking to its readable address.
