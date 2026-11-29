# Part 7: Going global

Many of the conferences on Ritrovo happen in Italy, and their audience reads
Italian. Now you see how the site already serves Italian: under the `/it/`
prefix, with Italian text for fifteen conferences and the front page, at
Italian addresses like `/it/conferenze`. Then you translate one of your own
conferences, give it an Italian address, load Ritrovo's Italian interface
strings, and learn which words on the page stay English, and why.

| | |
| :- | :- |
| You need | Part 6 finished |
| Kernel | `ghcr.io/jeremyandrews/trovato:nightly-cad74d6` |
| Ritrovo | `jeremyandrews/ritrovo` at `f48b9a10ea42b81746d2665500c578d8345ec7a1` |
| Time | about 20 minutes |

## Step 1: The site's two languages

Sign in as `admin` and open **Configuration > Languages**
(`/admin/config/languages`):

> The languages content can be written and read in. Each is served under its
> own address prefix.

![The languages screen: English, the default, and Italiano under /it/](images/part-07/languages.png)

| Name | Code | Address prefix | Direction | Weight |
| :- | :- | :- | :- | :- |
| English, marked Default | `en` | None | Left to right | 0 |
| Italiano | `it` | `/it/` | Left to right | 1 |

Ritrovo added Italian in Part 2, from `demo/config/language.it.yml`:

```yaml
id: it
label: Italiano
direction: ltr
is_default: false
weight: 1
```

The default language has no prefix. Below the table, **Serve the default
language under its prefix too (/en/...)** is off, so the kernel redirects an
address that starts with `/en/`, permanently, to the same address without it:

```bash
curl -s -o /dev/null -w '%{http_code} %{redirect_url}\n' \
  http://localhost:3000/en/conferences
```

```text
308 http://localhost:3000/conferences
```

Leave it off. Keep one address per page in the default language.

## Step 2: How a request gets its language

The kernel picks the language of each request in this order:

1. the address prefix: `/it/...` is Italian;
2. the browser's `Accept-Language` header;
3. the site default, English.

`LANGUAGE_NEGOTIATION_METHODS` sets which of the first two are used, and you
have not set it; the default is `url_prefix,accept_header`. Ask for the
English address with an Italian browser:

```bash
curl -s -H 'Accept-Language: it-IT,it' http://localhost:3000/conferences \
  | grep -o '<html[^>]*>'
```

```text
<html lang="it" dir="ltr">
```

Without the header, the same address answers `<html lang="en" dir="ltr">`.

Open <http://localhost:3000/it/> in the browser. The front page greets you in
Italian, with **Tutte le conferenze**, **Call for papers aperte** and **Cerca**
under the welcome text.

![The front page at /it/, its welcome text and buttons in Italian](images/part-07/italian-front.png)

## Step 3: An Italian conference

The fifteen Italian conferences you imported in Part 2 come from
`demo/config/seed-italian/`. Each conference has four files there: the item,
its Italian translation, and two aliases. The item itself is in English, with
`field_language: "it"`, which records that the conference is held in Italian.
Its Italian text is a separate **translation**, one `item_translation.*.it.yml`
file:

```yaml
item_id: 031e0e55-59d2-4f4c-a2e2-81c50bce5b62
language: it
title: "Codemotion Roma 2026"
fields:
  field_description:
  - type: paragraph
    data:
      text: "Codemotion è la più grande conferenza tech in Italia. Due giorni di talk, workshop e networking con oltre 2.000 sviluppatori da tutta Europa."
```

A translation holds only what differs: a title and any fields. When a page is
asked for in Italian, the kernel lays the translation over the item, field by
field, and shows the item's own value for every field the translation leaves
out.

The item is in English and its translation in Italian because the kernel applies
a translation only when the request is not in the default language. Stored the
other way round, the English text would never be shown. The seed's `README.md`
explains this under "Why the record is English and the translation Italian".

Open <http://localhost:3000/it/conferenze/rustlab-firenze-2026>.

![RustLab Firenze 2026 in Italian, with the EN switcher](images/part-07/italian-conference.png)

The description is Italian. The page has a language switcher, **EN**, that links
to the English page, `/item/{id}`; on the English page it reads **IT** and links
`/it/item/{id}`. Ritrovo's conference template draws it. Listings and the front
page have no switcher.

## Step 4: Translate a conference

Your three conferences from Part 1 have no Italian. Ritrovo's
`ritrovo_translate` plugin keeps a list of what is waiting. Open
<http://localhost:3000/admin/content/translations>. The admin menu has no link
to it, so type the address:

> Upcoming conferences with no translation in the site's other language.
> Italian conferences are translated into English, every other one into
> Italian. Translate opens the translate screen, which saves the translation.

![The translations queue, soonest conference first](images/part-07/translations-queue.png)

Each row has the conference's start date, stage, language, a **Translate into
it** link and an AI draft column. The list holds upcoming conferences, ordered
by start date, 50 to a page, so EuroRust 2027, in October, is near the bottom.
Go straight to its translate screen instead. You found its id in Part 6:

```bash
docker exec ritrovo-postgres psql -U trovato ritrovo -Atc \
  "select id from item where type = 'conference' and title = 'EuroRust 2027'"
```

Open `http://localhost:3000/admin/content/<that id>/translate/it`. **Translation
(it): EuroRust 2027** has one box per text field of the conference, each with
its English under it as "Original: ..." (or "The original is empty."). Fill
in four:

| Field | Value |
| :- | :- |
| Title | `EuroRust 2027 a Parigi` |
| City | `Parigi` |
| Country | `Francia` |
| Summary | `Rust in Europa, due giorni di talk.` |

The Summary's original shows as it is stored, with its text format:
`{"format":"filtered_html","value":"Rust in Europe, two days of talks."}`. Type
only the Italian text.

![The translate screen for EuroRust 2027, each box with its original](images/part-07/translate-screen.png)

Leave the other boxes empty. A box you leave empty is not translated, so the
page keeps the original: the website link stays what it is in English. Click
**Save translation**:

```text
Done: The it translation has been saved.
```

Open <http://localhost:3000/it/conferences/eurorust-2027>. The title is
"EuroRust 2027 a Parigi", the place "Parigi, Francia", and the **Website ↗**
link is still there. The Italian summary shows under the title, though the
English one does not: the translate screen saves it as a plain string, which is
what Ritrovo's template prints (Part 5, Step 3).

The description is not on the translate screen. It is a block list, and the
screen offers text fields only, so you write an Italian description in an
`item_translation.<id>.it.yml` file like the seed's and import it with `config
import`.

`ritrovo_translate` can also ask an AI provider for draft translations, three
conferences per cron run, which then show in the Draft column for an editor to
copy in. It is off unless the plugin variable `assist_enabled` is `1`, and it
needs an AI provider. This tutorial leaves it off; Part 9 sets up the
providers it would call. A draft is never
published by itself: a person saves the translation on this screen.

## Step 5: An Italian address

EuroRust's Italian page answers at `/it/conferences/eurorust-2027`: the kernel
strips `/it/`, finds the English alias, and serves the page in Italian. The
seeded conferences have Italian slugs, `/it/conferenze/...`. Give EuroRust one.

Open **Structure > URL aliases** (`/admin/structure/aliases`), click **Add URL
alias**, and fill in:

| Field | Value |
| :- | :- |
| Source path | `/item/<EuroRust's id>` |
| Alias path | `/conferenze/eurorust-2027` |
| Language | `it` |

**Language** already holds `en`; replace it with `it`. Click **Create alias**.
Now <http://localhost:3000/it/conferenze/eurorust-2027> is the Italian page, and
the old Italian address forwards to it:

```bash
curl -s -o /dev/null -w '%{http_code} %{redirect_url}\n' \
  http://localhost:3000/it/conferences/eurorust-2027
```

```text
308 http://localhost:3000/it/conferenze/eurorust-2027
```

The alias is `/conferenze/...`, not `/it/conferenze/...`. The kernel removes the
language prefix and records the language before it looks the alias up, so the
lookup is for `/conferenze/eurorust-2027` in Italian. An alias stored with `/it`
in it would answer only at `/it/it/...`. Ritrovo's Italian aliases are stored
the same way; this is the one for the listing:

```yaml
source: /gather/ritrovo.upcoming_conferences
alias: /conferenze
language: it
```

Pathauto does not make Italian aliases. Ritrovo's
`variable.pathauto_patterns.yml` lists Italian patterns next to the English
ones:

```yaml
  conference: conferences/[title]
  speaker: speakers/[title]
  # Italian patterns use the language prefix; the URL prefix negotiator
  # handles /it/ routing and language detection automatically.
  conference__it: it/conferenze/[title]
  speaker__it: it/relatori/[title]
```

The kernel reads one pattern per content type, `conference` and `speaker`,
and never looks at the `__it` keys. Saving a translation creates no alias. On
this site, the Italian slugs are the ones the seed brought and the ones you add
by hand.

Open <http://localhost:3000/it/conferenze>, the Italian listing.

![The Italian listing at /it/conferenze: Italian page, English labels](images/part-07/italian-listing.png)

The page is in Italian (`<html lang="it">`), and the main menu links stay under
`/it/`. Each conference card links to `/item/{id}`, with no prefix, so clicking
one opens the English page; the **IT** switcher there brings you back to
Italian. The footer links have no prefix either.

## Step 6: Interface strings

The listing's labels are English: the menu, "Upcoming Conferences", the filter
form, "View details →", the footer. These are interface strings, the words the
templates and the kernel write, not the content. Ritrovo has Italian for 54
interface strings in `demo/config/locale/it.po`, many of them the words on
this listing:

```text
msgid "Conferences"
msgstr "Conferenze"

msgid "Page not found"
msgstr "Pagina non trovata"
```

Load them into the site's catalogue:

```bash
docker exec ritrovo-kernel ./trovato locale import --language it /ritrovo/demo/config/locale/it.po
```

It prints a log line, then:

```text
Imported 54 translations into 'it'.
Running servers have dropped their cached copies; the next request reads the database.
```

The import changes a string only where the kernel passes it through its
translation function (`t` in a template, `i18n::translate` in the kernel's own
code), and only if `it.po` has it. On this site you can see it in one place: the
error page. Open an address that does not exist,
<http://localhost:3000/it/pagina-inesistente>. Its heading, and the title in the
browser tab, read `Pagina non trovata`. At
<http://localhost:3000/pagina-inesistente> it reads `Page not found`. The rest
of the page stays English. `it.po` has no Italian for the line `Not Found` under
the heading or for the link home. The kernel writes the search box's labels as
English text, not through `t`, so its **Search** button stays English, although
`it.po` translates "Search".

Ritrovo's templates write their labels as plain English text, and its menu and
filter labels are English values in its config. Neither goes through `t`, so
the import does not reach them.

On this site, Italian visitors read in Italian:

- each translated conference's title, description and the fields you
  translated;
- the front page text, and its three buttons, which Ritrovo's front page
  template writes in both languages;
- the error page's heading.

Everything else stays English: the menu, the listing and filter labels, tile
titles such as "Recent Comments", the "Similar conferences" link and the
"Comments" heading, and the footer.

`config export` writes each imported string as a `locale_string.*.yml` record,
so the strings move with the rest of the site's configuration.

> **Do it this way.** Store a translated alias without the language prefix
> ([Part 10: translation](part-10-best-practices.md#translation)). Keep the
> item in the default language and the other language in a translation, and
> leave a box empty on the translate screen to keep the original.

[Part 8](part-08-production-ready.md) gets the site ready for real traffic.
