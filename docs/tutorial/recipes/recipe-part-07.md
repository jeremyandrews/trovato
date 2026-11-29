# Recipe: Part 7: Going global

> **Synced with:** `docs/tutorial/part-07-going-global.md`
> **Sync hash:** 5eb0eb72
> **Last verified:** 2026-11-29
>
> Before you start, run `docs/tutorial/recipes/sync-check.sh` to check that this recipe matches the current tutorial.

---

## Prerequisites

- Part 6 finished. Signed in as `admin` / `ritrovo-tutorial-pw`.
- Kernel `ghcr.io/jeremyandrews/trovato:nightly-cad74d6`; Ritrovo at `f48b9a10ea42b81746d2665500c578d8345ec7a1`.

---

## Step 1: The site's two languages

`[UI]` Open **Configuration > Languages** (`/admin/config/languages`). Leave **Serve the default language under its prefix too (/en/...)** off.

**Verify:**

| Name | Code | Address prefix | Direction | Weight |
| :- | :- | :- | :- | :- |
| English, marked Default | `en` | None | Left to right | 0 |
| Italiano | `it` | `/it/` | Left to right | 1 |

`[CLI]`

```bash
curl -s -o /dev/null -w '%{http_code} %{redirect_url}\n' \
  http://localhost:3000/en/conferences
```

**Verify:**

```text
308 http://localhost:3000/conferences
```

---

## Step 2: How a request gets its language

`[CLI]`

```bash
curl -s -H 'Accept-Language: it-IT,it' http://localhost:3000/conferences \
  | grep -o '<html[^>]*>'
```

**Verify:**

```text
<html lang="it" dir="ltr">
```

Without the header, the same address answers `<html lang="en" dir="ltr">`.

`[UI]` Open <http://localhost:3000/it/>.

**Verify:** The front page is in Italian, with **Tutte le conferenze**, **Call for papers aperte** and **Cerca** under the welcome text.

---

## Step 3: An Italian conference

`[UI]` Open <http://localhost:3000/it/conferenze/rustlab-firenze-2026>.

**Verify:** The description is Italian. The language switcher reads **EN** and links to the English page, `/item/{id}`; on the English page it reads **IT** and links `/it/item/{id}`.

---

## Step 4: Translate a conference

`[UI]` Type the address <http://localhost:3000/admin/content/translations>.

**Verify:** The queue lists upcoming conferences with no translation, each row with start date, stage, language, a **Translate into it** link and an AI draft column.

`[CLI]`

```bash
docker exec ritrovo-postgres psql -U trovato ritrovo -Atc \
  "select id from item where type = 'conference' and title = 'EuroRust 2027'"
```

`[UI]` Open `http://localhost:3000/admin/content/<that id>/translate/it`. In **Translation (it): EuroRust 2027**, fill in four boxes and leave the rest empty:

| Field | Value |
| :- | :- |
| Title | `EuroRust 2027 a Parigi` |
| City | `Parigi` |
| Country | `Francia` |
| Summary | `Rust in Europa, due giorni di talk.` |

The Summary's original shows as `{"format":"filtered_html","value":"Rust in Europe, two days of talks."}`; type only the Italian text. Click **Save translation**.

**Verify:**

```text
Done: The it translation has been saved.
```

`[UI]` Open <http://localhost:3000/it/conferences/eurorust-2027>.

**Verify:** The title is "EuroRust 2027 a Parigi", the place "Parigi, Francia", and the **Website ↗** link is still there. The Italian summary, `Rust in Europa, due giorni di talk.`, shows under the title.

---

## Step 5: An Italian address

`[UI]` Open **Structure > URL aliases** (`/admin/structure/aliases`), click **Add URL alias**, and fill in:

| Field | Value |
| :- | :- |
| Source path | `/item/<EuroRust's id>` |
| Alias path | `/conferenze/eurorust-2027` |
| Language | `it` |

**Language** already holds `en`; replace it with `it`. Click **Create alias**.

`[CLI]`

```bash
curl -s -o /dev/null -w '%{http_code} %{redirect_url}\n' \
  http://localhost:3000/it/conferences/eurorust-2027
```

**Verify:** <http://localhost:3000/it/conferenze/eurorust-2027> is the Italian page, and the `curl` prints:

```text
308 http://localhost:3000/it/conferenze/eurorust-2027
```

`[UI]` Open <http://localhost:3000/it/conferenze>.

**Verify:** The page is `<html lang="it">` and the main menu links stay under `/it/`. Each card links to `/item/{id}` with no prefix, and the footer links have no prefix.

---

## Step 6: Interface strings

`[CLI]` Import Ritrovo's Italian interface strings:

```bash
docker exec ritrovo-kernel ./trovato locale import --language it /ritrovo/demo/config/locale/it.po
```

**Verify:** After a log line, it prints `Imported 54 translations into 'it'.` and `Running servers have dropped their cached copies; the next request reads the database.`

`[UI]` Open `http://localhost:3000/it/pagina-inesistente`, then `http://localhost:3000/pagina-inesistente`.

**Verify:** The first page's heading and browser tab title read `Pagina non trovata`, the second's heading `Page not found`. On `/it/conferenze`, the menu, the listing and filter labels and the footer stay in English. On an Italian conference page, such as `/it/conferenze/rustlab-firenze-2026`, the "Recent Comments" tile title, the "Similar conferences" link and the "Comments" heading stay in English too. Translated conference fields and the front page text and its three buttons are in Italian.
