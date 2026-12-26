# Recipe: Part 3: Look and feel, and finding a conference

> **Synced with:** `docs/tutorial/part-03-look-and-feel.md`
> **Sync hash:** 918f4477
> **Last verified:** 2026-11-29
>
> Before you start, run `docs/tutorial/recipes/sync-check.sh` to check that this recipe matches the current tutorial.

---

## Prerequisites

- Part 2 finished: `ritrovo-kernel` running `ghcr.io/jeremyandrews/trovato:nightly-cad74d6` with `TEMPLATES_DIR=/app/templates:/ritrovo/docs/tutorial/templates`, Ritrovo at `f48b9a10ea42b81746d2665500c578d8345ec7a1` mounted at `/ritrovo`, the import done.
- Two browser windows: a private window (visitor) and a normal window where you sign in as `admin` / `ritrovo-tutorial-pw`.
- An image file on your machine, a PNG or JPEG under 10 MB (Step 6).

`[UI]` Open `http://localhost:3000/` in the private window.

**Verify:** From the top: the header with the brand and the main menu (Conferences, Speakers, Call for Papers, Topics, Similar), the introduction "Find your next conference", an empty "Comments" section (Part 6 turns it off), three buttons, six "Upcoming conferences" cards, then four tiles: Conferences This Month, CFPs Closing Soon, Topic Cloud and Recent Comments.

---

## Step 1: Which file draws what

`[CLI]`

```bash
docker exec ritrovo-kernel find /ritrovo/docs/tutorial/templates -name '*.html'
```

**Verify:** The list includes `page.html`, `page--front.html`, `elements/item--conference.html`, `elements/item--speaker.html`, `gather/query--ritrovo.upcoming_conferences.html` and its siblings, `gather/includes/conf-card.html`, and a `page--item--{uuid}.html` file whose first line is:

```text
{% extends "page--front.html" %}
```

The kernel reads templates once, at start: after changing one, restart the kernel. If a template does not parse, the kernel does not start, and the log names the file, the line and the column.

---

## Step 2: The conference page

`[UI]` In the private window, visit a seed conference. Codemotion Roma 2026 is at `/item/031e0e55-59d2-4f4c-a2e2-81c50bce5b62` on every Ritrovo site. Open `docs/tutorial/templates/elements/item--conference.html` beside it.

**Verify:** The page has, in order: the breadcrumb "Home › Web Platform › Codemotion Roma 2026"; the title; dates, place and a language badge; a CFP badge when a deadline applies; the topic pills; the logo, description, links and CFP deadline where the conference has them; a "Similar conferences" link; Speakers; then the kernel's Comments section.

---

## Step 3: Speakers

`[UI]` In the normal window, signed in as `admin`, open **Content > Content** (`/admin/content`), type `RustConf 2027` in **Title contains**, click **Filter**, then **Edit RustConf 2027**.

1. Find **Speakers**. Its box says "Search Speaker...".
2. Type `Ada`, and click **Ada Okonkwo** when it is offered.
3. Leave **Move to stage** on "Stay on Live" (Live is the public stage; Part 4 covers stages).
4. Click **Save**.

**Verify:**

```text
Done: Conference RustConf 2027 has been updated.
```

`[UI]` Visit `/conferences/rustconf-2027`, then `/speakers/ada-okonkwo`, then `/speakers`.

**Verify:** The conference page ends with "Speakers" and a link to Ada Okonkwo. Her page lists, under "Conferences", RustConf 2027 and the four seed conferences she already spoke at. `/speakers` lists every speaker A to Z, 24 to a page, each card with the speaker's initial instead of a photo.

---

## Step 4: Finding a conference

### 4.1 Filters on the listing

`[UI]` Visit `/conferences`. Type `Germany` in **Country** and click **Apply**.

**Verify:** The address becomes:

```text
/conferences?fields.field_topics=&fields.field_country=Germany&fields.field_online=&fields.field_language=&op=
```

`[UI]` Open each address. Card counts in the test run (yours depend on the date and on confs.tech):

| Address | Cards |
| :- | :- |
| `/conferences` | 23 |
| `/conferences?fields.field_country=Germany` | 5 |
| `/conferences?fields.field_country=Germany&fields.field_language=de` | 2 |
| `/conferences?fields.field_online=true` | 8 |

**Verify:** `/conferences?fields.field_country=Germany` gives the same listing as the form's address.

### 4.2 Topic pages

`[UI]` On `/conferences`, pick **Infrastructure** in the Topic select. Then visit `/topics/infrastructure` and `/topics/rust`.

**Verify:** The Infrastructure listing includes the DevOps conferences. `/topics/infrastructure` has the breadcrumb "Home › Topics › Infrastructure" (6 cards in the test run). `/topics/rust` says "No upcoming conferences found for this topic."

### 4.3 Country and city

`[UI]` Visit `/location/Germany`, `/location/Germany/Munich` and `/location/germany`.

**Verify:** In the test run `/location/Germany` showed 5 cards and `/location/Germany/Munich` showed 2. `/location/germany` shows nothing, because the match is exact.

---

## Step 5: Regions, tiles and menus

### 5.1 The tiles screen

`[UI]` Open **Structure > Tiles** (`/admin/structure/tiles`).

**Verify:** Nine tiles grouped by region:

| Region | Tile | Type |
| :- | :- | :- |
| footer | About Ritrovo (`footer_info`) | custom_html |
| header | Search (`search_box`) | custom_html |
| navigation | Upcoming conferences (`front_upcoming`) | custom_html |
| sidebar | My Subscriptions (`my_subscriptions`) | custom_html |
| sidebar | Ask Ritrovo (`ask_ritrovo`) | chat |
| sidebar | Conferences This Month (`conferences_this_month`) | custom_html |
| sidebar | CFPs Closing Soon (`cfps_closing_soon`) | custom_html |
| sidebar | Topic Cloud (`topic_cloud`) | custom_html |
| sidebar | Recent Comments (`recent_comments`) | custom_html |

### 5.2 Compare the two windows

`[UI]` Load the front page in both windows.

**Verify:** Signed in, the front page shows My Subscriptions and Ask Ritrovo. In the private window neither appears.

### 5.3 The tile form

`[UI]` Click **Edit My Subscriptions**. Do not save it.

**Verify:** The form has **Show to** (Everyone, Anonymous visitors only, Signed-in users only) and **Content types**, and no control for `paths`, `paths_exclude` or `roles`. It says "Show to: Everyone". The Region list offers Sidebar, Header, Footer, Content top and Content bottom, with no Navigation. Do not save the Upcoming conferences tile from this form.

### 5.4 A gather tile of your own

`[UI]` On the tiles screen:

1. Click **Add tile**.
2. **Machine name** `sidebar_speakers`, **Label** `Speakers`, **Region** Sidebar, **Type** Gather query.
3. **Query ID** `ritrovo.all_speakers`, **Items** `3`.
4. **Weight** `20`. Leave **Show to** on Everyone and **Active** ticked.
5. Click **Save**.

Reload the front page in the private window.

**Verify:** A Speakers tile lists Ada Okonkwo, Bruno Sala and Chiara Ferri, each linking to the speaker's page, and a "More" link to `/speakers`. The header shows the word "Search" with no box to type in.

### 5.5 Menus

`[UI]` Open **Structure > Menus** (`/admin/structure/menus`), then click **Edit links in Main navigation**.

**Verify:** Main navigation has 5 links and Footer has 5. Under them, "Plugin-registered navigation" lists plugin entries, read-only. The main menu:

| Title | Path | Weight |
| :- | :- | :- |
| Conferences | `/conferences` | 0 |
| Speakers | `/speakers` | 5 |
| Call for Papers | `/cfps` | 10 |
| Topics | `/topics` | 15 |
| Similar | `/conferences/similar` | 20 |

The footer holds About, Contact, API documentation, Data sources and Privacy. `/api-docs` answers "Page not found".

---

## Step 6: Files and images

### 6.1 Upload a logo

`[UI]` From **Content > Content**, open **Edit RustConf 2027**.

1. Under **Logo**, choose your image file with the file button. Wait for the preview and the **Remove** button.
2. Leave **Move to stage** on "Stay on Live" and click **Save**.

Visit `/conferences/rustconf-2027`.

**Verify:** The logo sits under the dates and badges, above the links, with the fallback alternative text. The browser's element inspector shows (your path differs; View Source writes each `/` as `&#x2F;`):

```text
<img src="/files/2026/11/…_logo.png" alt="RustConf 2027 logo" loading="lazy">
```

### 6.2 The file, and the accessibility report

`[UI]` Open **Content > Files** (`/admin/content/files`) and click **View** followed by your file's name on its row. Then open **Reports > Accessibility** (`/admin/reports/accessibility`).

**Verify:** The files list shows your file with its type, size, owner and Status Permanent. The file page names the file's media item and says "No alt text". The report says:

```text
1 image has no text alternative. A screen reader says nothing useful for it, and nothing shows if it fails to load.
```

### 6.3 Add alternative text

`[UI]` Follow the link "Add a text alternative to" followed by your file's name to the edit form of the file's media item. In **Alternative text**, type `RustConf logo` and click **Save**. Reload the conference page and the accessibility report.

**Verify:** The `alt` on the conference page is your text. The report says "Every image has a text alternative."

### 6.4 Image styles

`[UI]` Open your logo's public URL with `/files/` changed to `/files/styles/thumbnail/`.

**Verify:** A resized copy (thumbnail is cropped to 100x100). The copy is JPEG data, whatever the original was.

---

## Step 7: The front page

`[UI]` Open **Configuration > Site settings** (`/admin/config/site`). In the **Front page** section, set **Default front page** to `/conferences` and click **Save settings**.

**Verify:**

```text
Done: Settings saved successfully.
```

The page also warns that the session cookie is not Secure (`COOKIE_SECURE=never` from Part 1; Part 8 explains it).

Reload `/` in the private window: it shows "Upcoming Conferences", the full listing with its filters.

`[UI]` Set **Default front page** to `/no/such/path` and click **Save settings**.

**Verify:** The form refuses:

```text
Front page /no/such/path does not resolve: this site answers 404 Not Found there.
```

`[UI]` Set **Default front page** to `/item/7c1d4c55-2d39-4b4a-9a3e-0b1f6a2c9e06` and click **Save settings**.

**Verify:** `/` in the private window shows the welcome item with the front page layout, and the Speakers tile from Step 5.
