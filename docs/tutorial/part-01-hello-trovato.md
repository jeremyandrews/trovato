# Part 1: Hello, Trovato

By the end of this part you have a Trovato site running on your machine, a
`conference` content type you built yourself, three conferences, and a page at
`/conferences` that lists them, soonest first, each at a readable address like
`/conferences/rustconf-2027`. It is small, but it is the whole shape of a
Trovato site: a content type, items, a listing and URLs. Every later part adds
to it.

This tutorial builds **Ritrovo**, a site that lists technology conferences. In
Part 2 you swap your hand-built pieces for Ritrovo's real ones, so building
them by hand first is how you learn what they are.

| | |
| :- | :- |
| You need | Docker, a web browser, and (from Part 2) a Rust toolchain |
| Kernel | `ghcr.io/jeremyandrews/trovato:nightly-cad74d6` |
| Ritrovo | `jeremyandrews/ritrovo` at `f48b9a10ea42b81746d2665500c578d8345ec7a1` (from Part 2) |
| Time | about 30 minutes |

The kernel image is the nightly build of the kernel's `main` branch at commit
`cad74d6`. The tutorial runs that image and nothing else, so what you see
matches what the text says. Ritrovo's `kernel-release.toml` names an older
nightly, `nightly-3a3572d`. This one is newer, fixes several forms the later
parts use, and can import Ritrovo's Italian interface strings (Part 7).
Ritrovo's plugins are built for kernel API 0.106, and this kernel serves 0.106,
so they load on it unchanged.

## Step 1: Run the kernel

Trovato needs PostgreSQL and Redis. You run all three in Docker, on one network
so they can find each other by name.

```bash
docker network create ritrovo

docker run -d --name ritrovo-postgres --network ritrovo \
  -e POSTGRES_USER=trovato -e POSTGRES_PASSWORD=trovato -e POSTGRES_DB=ritrovo \
  -v ritrovo-pg:/var/lib/postgresql/data \
  pgvector/pgvector:pg16

docker run -d --name ritrovo-redis --network ritrovo redis:7-alpine
```

The Postgres image is plain Postgres 16 with the `pgvector` extension. Ritrovo
uses it in Part 9 to find similar conferences, and it costs nothing until then.

Give Postgres a few seconds to create its database, then start the kernel:

```bash
docker run -d --name ritrovo-kernel --network ritrovo -p 3000:3000 \
  -e DATABASE_URL=postgres://trovato:trovato@ritrovo-postgres:5432/ritrovo \
  -e REDIS_URL=redis://ritrovo-redis:6379/0 \
  -e CRON_KEY=tutorial-cron-key \
  -e COOKIE_SECURE=never \
  ghcr.io/jeremyandrews/trovato:nightly-cad74d6
```

Each setting is an environment variable:

- `DATABASE_URL` and `REDIS_URL` point at the two containers you started.
- `CRON_KEY` is the secret in the URL that lets something outside the site
  run its scheduled tasks. The kernel also runs them itself, as Part 2 shows.
- `COOKIE_SECURE=never` lets the session cookie travel over plain `http://`.
  The kernel marks the cookie `Secure` by default. Chrome and Firefox make an
  exception for `localhost`. Safari does not, and no browser does for another
  host name or a LAN address. This line keeps sign-in working in every
  browser. It stays on your machine; Part 8 says to drop it only for a
  site served over HTTPS.

On its first start the kernel creates its tables. Check that it is up:

```bash
curl http://localhost:3000/health
```

You should see `{"status":"healthy"}` within a few seconds. If `curl` says the
connection was reset or the server sent an empty reply, the kernel is still
starting: try again. If it never
answers, `docker logs ritrovo-kernel` shows why. The usual cause is starting
the kernel before Postgres was ready; `docker restart ritrovo-kernel` fixes it.

### The installer

Open <http://localhost:3000>. A new site sends every request to the installer.

![The installer's first screen, with PostgreSQL, Redis and the migrations checked](images/part-01/installer-welcome.png)

1. **Welcome** checks the database, Redis and the migrations. Click
   **Continue**.
2. **Create Admin Account**: username `admin`, an email address such as
   `admin@ritrovo.example`, and a password of at least 12 characters, typed
   again under **Confirm Password**. This tutorial uses `ritrovo-tutorial-pw`.
   Click **Create Admin Account**.
3. **Site Configuration**: Site Name `Ritrovo`, Site Slogan
   `Conferences worth the trip`, and a Site Email such as
   `site@ritrovo.example`. Click **Save and Continue**.
4. **Installation Complete.**

The installer does not sign you in. Go to <http://localhost:3000/user/login>
and sign in as `admin`.

The **Admin** pages live under `/admin`. The dashboard there shows your recent
items, anything waiting for review, and whether scheduled tasks are running.
Press `/` on any admin page, outside a text field, or click **Quick search**, to
find a screen by name. Your preferences (`/admin/preferences`) can add
Control+K (Command+K on a Mac).

The dashboard's **Recent errors** panel already lists
`JWT_SECRET is not configured; OAuth2 disabled`. The bundled OAuth2 plugin needs
a signing secret and has none yet. Nothing in this tutorial uses OAuth2. Part 8
sets the secret, and from then on the kernel stops logging it.

## Step 2: A content type

Every piece of content in Trovato is an **item**. An item has a **content
type**, and the type says which fields the item has. A fresh site has a few
types already (Basic Page, Blog Post, Media). Ritrovo needs a `conference` type.
Pages, the bundled blog and menus need no code at all; [Building your first
site](../building-your-first-site.md) covers them.

Go to **Structure > Content types** (`/admin/structure/types`) and click
**Add content type**. Fill in:

| Field | Value |
| :- | :- |
| Name | `Conference` |
| Machine name | `conference` |
| Description | `A tech conference or meetup event` |
| Title field label | `Conference Name` |
| Published by default | checked |

Leave the rest as it is and click **Save content type**.

### Fields

Click **Manage fields of Conference**
(`/admin/structure/types/conference/fields`). The table lists the built-in
Title. Below it is **Add a new field**. Add these nine fields, one at a time:
type the label, set the machine name, choose the type, click **Add field**.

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

The machine name fills itself in from the label. For Website URL it suggests
`field_website_url`: change it to `field_url`. The other eight suggestions are
already right. (A CFP is a call for papers, the window in which a conference
takes talk proposals.)

In Part 2 you import Ritrovo's own `conference` type over this one. It uses
exactly these machine names, so the conferences you are about to type keep their
values. A machine name and a field's type cannot change once the field exists.

Two fields need more. Click **Edit Start Date**, check **Required** and
**Filterable and sortable**, and save. Then edit End Date and check
**Required**.

**Filterable and sortable** builds a database index on the field. Your listing
in Step 4 sorts on the start date, and with thousands of conferences in Part 2
the index is what keeps that sort fast. Turn it on only for fields you filter
or sort on: every index costs a little on every save. A field you never mark
is also indexed once a gather filters or sorts on it, and saving the field's
form sets it on or off for good.

![The conference type's fields, with Start Date required and indexed](images/part-01/field-management.png)

The add-field list has no File or rich text kind. Those fields come from
configuration, which Part 2 imports.

## Step 3: Three conferences

Go to **Content > Add content** (`/admin/content/add`) and choose
**Conference**. The kernel builds the form from the fields you defined: date
pickers for the dates, a checkbox for Online, a text area with a format
selector for Summary.

![The form for a new conference](images/part-01/content-add-form.png)

Create three conferences. Leave a field empty when the table has no value for
it, and keep **Published** checked.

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

After each **Save** you land on the content list with a message like
`Done: Conference RustConf 2027 has been created.`

Click a title in the list to open its edit form, then the **View** tab to open
the item. Every item has an address of the form `/item/{id}`, where the id is a
UUID. With no template of its own, the item page shows each field, most with its
label. Part 3 gives conferences a proper page.

The same item is JSON at `/api/v1/item/{id}`. Copy the id from the address bar:

```bash
curl http://localhost:3000/api/v1/item/YOUR-ITEM-ID
```

The answer has the item's `title`, `status`, `created` and `changed` (Unix
timestamps), and its field values under `fields`, keyed by machine name.

## Step 4: A gather

You have conferences, but no page that lists them. A **gather** is a stored
query: which items, filtered how, sorted how, shown how. The kernel turns it
into SQL, adds a pager, and renders the result.

Go to **Structure > Gathers** (`/admin/gather`) and click **Create query**.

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

`fields.` reaches into an item's fields by machine name. `current_date` is not
text: the kernel replaces it with today's date when the query runs. With
Greater than, a conference leaves the listing on the day it starts. The form has
no "greater or equal"; Ritrovo's own gather, which you import in Part 2, sets
it in configuration.

Click **Add sort**: field `fields.field_start_date`, direction Ascending.

Under **Display configuration** set:

| Field | Value |
| :- | :- |
| Format | List of items |
| Items per page | `25` |
| Empty text | `No conferences found.` |
| Canonical URL | `/conferences` |

Click **Load preview** to see the rows the query finds, then **Create query**.

![The gather form with three filters and a sort](images/part-01/gather-form.png)

Every gather is served at `/gather/{query_id}`. Saving one with a canonical URL
also adds a permanent redirect from that address to the canonical one, and
points the gather's pager links and filter form there too:

```bash
curl -s -o /dev/null -w '%{http_code} %{redirect_url}\n' http://localhost:3000/gather/upcoming_conferences
```

```text
301 http://localhost:3000/conferences
```

Nothing answers at `/conferences` yet, so the redirect lands on a 404 for the
moment. A URL alias fixes it.

### The alias

Go to **Structure > URL aliases** (`/admin/structure/aliases`), click
**Add URL alias**, and fill in:

| Field | Value |
| :- | :- |
| Source path | `/gather/upcoming_conferences` |
| Alias path | `/conferences` |

Click **Create alias**, then open <http://localhost:3000/conferences>.

![Three conferences listed at /conferences, soonest first](images/part-01/conferences-listing.png)

WasmCon (July) comes first, then RustConf (September), then EuroRust (October).
The date under each title is the day you created the item, not its start date.
Each row links to its item. If the page is empty, check the three filters: a
typo in `fields.field_start_date` matches nothing.

An alias is a row that maps a public path to an internal one. The kernel looks
up a request for `/conferences`, rewrites it to `/gather/upcoming_conferences`,
and handles it as if you had asked for that. The same mechanism gives items
their readable addresses in the next step.

The gather is also JSON:

```bash
curl http://localhost:3000/api/v1/query/upcoming_conferences/execute
```

## Step 5: Readable addresses

`/item/01a224a9-671d-…` is not an address anyone will share. **Pathauto**
gives every new item an alias built from a pattern.

Go to **Structure > URL alias patterns** (`/admin/config/pathauto`). In the
Conference row, enter:

```text
conferences/[title]
```

Click **Save configuration**. The pattern applies to items saved from now on.
Your three conferences already exist, so click **Regenerate aliases for
Conference**, then confirm. The screen reports
`Done: 3 aliases created or updated for 'conference'.`

![The URL alias patterns screen with the conference pattern](images/part-01/pathauto.png)

Pathauto lowercases `[title]` and turns anything that is not a letter or digit
into a hyphen:

```bash
curl -s -o /dev/null -w '%{http_code}\n' http://localhost:3000/conferences/rustconf-2027
curl -s -o /dev/null -w '%{http_code}\n' http://localhost:3000/conferences/eurorust-2027
curl -s -o /dev/null -w '%{http_code}\n' http://localhost:3000/conferences/wasmcon-online-2027
```

Each prints `200`.

Open `/conferences` again: three conferences, soonest first, each linking to its
readable address.

![The same three conferences at /conferences, soonest first](images/part-01/conferences-final.png)

> **Do it this way.** Pick machine names once and keep them: a field's name is
> its key in every item, every gather and every template
> ([Part 10: content types](part-10-best-practices.md#content-types)). Index the
> fields you filter or sort on, and no others.

[Part 2](part-02-ritrovo-importer.md) builds Ritrovo from source, imports its
real configuration over what you built here, and fills the site with thousands
of conferences.
