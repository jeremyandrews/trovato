# Part 3: Look and feel, and finding a conference

At the end of Part 2 the site had thousands of conferences and Ritrovo's
templates already drawing them. You find out which file draws which page, so you
can look at any screen of the site and know where it comes from. You give a
conference a speaker and a logo, find conferences by topic, country and city,
place a tile of your own, and see how the front page is chosen. By the end a
visitor sees a conference site, and can find a conference near them or on a
subject they care about.

| | |
| :- | :- |
| You need | Part 2 finished |
| Kernel | `ghcr.io/jeremyandrews/trovato:nightly-cad74d6` |
| Ritrovo | `jeremyandrews/ritrovo` at `f48b9a10ea42b81746d2665500c578d8345ec7a1` |
| Time | about 30 minutes |

Open `http://localhost:3000/` in a private window, so you see what a visitor
sees.

![The front page: the intro, an empty Comments section, the upcoming conferences and four tiles under them; Recent Comments already lists two comments from Part 6](images/part-03/front-page.png)

From the top: the header with the brand and the main menu (Conferences,
Speakers, Call for Papers, Topics, Similar), the introduction "Find your next
conference", an empty "Comments" section (Part 6 turns it off), three buttons,
six "Upcoming conferences" cards, then four tiles: Conferences This Month, CFPs
Closing Soon, Topic Cloud and Recent Comments.

## Step 1: Which file draws what

The kernel draws every page it sends with templates: text files in the
[Tera](https://keats.github.io/tera/) language, which looks like Jinja. The
kernel finds them through `TEMPLATES_DIR`, the search path you set in Part 2:

```text
TEMPLATES_DIR=/app/templates:/ritrovo/docs/tutorial/templates
```

The kernel loads every directory on the list into one set. A template's name is
its path inside its directory, such as `elements/item--conference.html` or
`gather/query--ritrovo.by_city.html`. When two directories hold a template of
the same name, the later one wins. That is how Ritrovo's `page.html` replaces
the kernel's: same name, later directory. The kernel skips a directory that
does not exist, without an error.

List what Ritrovo brings:

```bash
docker exec ritrovo-kernel find /ritrovo/docs/tutorial/templates -name '*.html'
```

The ones this part reads:

- `page.html`, the layout around every public page: header, menus, regions,
  footer. It loads `/static/css/ritrovo.css`, which comes from the last entry on
  `STATIC_DIR`.
- `page--front.html`, the front page's layout.
- `elements/item--conference.html` and `elements/item--speaker.html`, one
  conference and one speaker.
- `gather/query--ritrovo.upcoming_conferences.html` and its siblings, one per
  Ritrovo gather. The conference listings draw their rows with
  `gather/includes/conf-card.html`.

### Suggestions

For each thing it draws, the kernel builds a list of template names, most
specific first, and uses the first one that exists. The kernel calls these
lists suggestions.

| What | Suggestions, in order |
| :- | :- |
| An item | `elements/item--{type}--{id}.html`, `elements/item--{type}.html`, `elements/item.html`, each before the kernel's own `lens/full--{type}--{id}.html`, `lens/full--{type}.html` or `lens/full.html` at its level |
| A gather | `gather/query--{query_id}.html`, `gather/query--{format}.html`, `gather/query.html` |
| A page | `page--{path, with / as --}.html`, `page--admin.html` (admin paths only), `page.html` |
| A tile | `elements/tile--{type}--{machine_name}.html`, `elements/tile--{type}.html` |

So the kernel draws a conference with `elements/item--conference.html`, because
no file names one conference by its id. The `/conferences` listing is the gather
`ritrovo.upcoming_conferences`, so
`gather/query--ritrovo.upcoming_conferences.html` draws it. `/topics` would use
`page--topics.html` if one existed, and otherwise `page.html`.

`page--front.html` applies only to the kernel's own front page, the list of
promoted items. Ritrovo's front page is an item (Step 7), and an item's page is
drawn under the path `/item/{uuid}`, so its page suggestion is
`page--item--{uuid}.html`. Ritrovo has a file of that name. Its first line is
all the code; the rest is a comment:

```text
{% extends "page--front.html" %}
```

That one line gives the welcome item the front page layout.

### What a template is given

Each template gets values to draw from. The ones Ritrovo uses most:

- An item template gets `item` (its title and `item.fields`),
  `referenced_items` (the items its reference fields point at),
  `referenced_files` (the files its File fields hold, each with a `url` and an
  `alt`), `referenced_tags` (its category terms, with labels and links),
  `reverse_references` (the items whose reference fields point at this one),
  `safe_urls` (its link fields, only when they are `http` or `https`), and
  `viewer` (who is looking).
- A page template gets `title`, `content` (the item or gather, already drawn),
  `breadcrumbs`, the menus, and `regions`: the rendered tiles of each of the
  theme's regions by machine name (the standard twelve are `top_bar`, `header`,
  `navigation`, `hero`, `breadcrumb`, `content_top`, `content_bottom`,
  `sidebar`, `sidebar_second`, `footer_top`, `footer` and `footer_bottom`; a
  theme may declare more, see [Regions and tiles](../regions.md)).
  `header_tiles`, `navigation_tiles`, `sidebar_tiles` and `footer_tiles` are
  still filled and go in the next release.
- A gather template gets `rows`, `total`, `page`, `total_pages`,
  `exposed_filters` and `filter_values`, and `pager` when there is more than one
  page.

### The comment thread

An item's comments are drawn by `elements/comments.html`, under the item, and
a site overrides it like any other template. It is given:

| Variable | What it holds |
| :- | :- |
| `comments` | This page of the thread, in order. Each has `id`, `depth` (0 when the type's thread is flat), `created`, `author_name`, `author_url` (the author's account page, or null when this viewer may not read it), `subject` (plain text, may be null), `body_html` (already filtered by the comment's text format; print it with `safe`), `fields_html` (the fields the comment type adds, drawn; print it with `safe`, empty when there are none), `fields` (the same values by name, as typed), `can_edit`, `can_delete`, `in_reply_to` (from depth 4, the name of the author it answers when that comment is on the same page, or null), `in_reply_to_earlier_page` (from depth 4, true when the comment it answers is on an earlier page) and, for nesting replies as lists, `replies_follow` (its replies follow, so its `<li>` stays open around their `<ol>`) and `lists_closed` (how many reply lists end after it) |
| `total` | How many comments a visitor sees in the whole thread. A reply under a comment that is not published is not counted |
| `item_id` | The item's id |
| `comments_open` | Whether the item takes new comments |
| `can_comment` | Whether this viewer may post one; `can_reply` is the same value |
| `user_logged_in` | Whether the viewer is signed in |
| `current_path` | The page's path, for a login link's `destination` and the pager |
| `comment_outcome` | The page address's `?comment=` value, or null. The kernel sets it to say what just happened to a comment this viewer posted, edited or deleted: `posted`, `pending`, `updated`, `deleted` or `error`. Anyone can put another value in a link, so compare it rather than print it unescaped |
| `comment_page`, `comment_pages` | The thread's page shown, and how many there are. `?page=N` answers with a redirect to the address of page N, which carries a cursor (`?after=`), for up to 200 pages; a larger N goes to the first page |
| `comment_next`, `comment_first` | The addresses of the next page and of the first, in a thread of more than 200 pages, which is not paged by number; otherwise null |
| `comment_form` | Only when `can_comment`: the comment form, already rendered. Print it with `{{ comment_form \| safe }}`. It is the only way a site template posts a comment: the thread carries no `csrf_token` and the submit route accepts no `_csrf` field since 0.108.0, so a form must post the pipeline's `_token` and `_form_build_id`, which only `comment_form` has |

`crates/kernel/tests/comment_site_template_test.rs` renders a template that
prints every one of these, so a release that drops one fails its tests rather
than a site's thread.

A comment's own pages (reply, edit, delete) are drawn by `comment-page.html`. When
a writer asks for a preview, that page has it as `preview`, with `author_name`,
`created`, `subject`, `body_html`, `fields_html` and `fields` as above. Print
`preview.fields_html` with `safe`, or the preview leaves out the added fields.

### When a template is wrong

The kernel reads templates once, at start. After you change one, restart the
kernel to see the change.

A template that does not parse stops the kernel from starting, and the log names
the file, the line and the column.

What a template does when it parses but fails while drawing depends on its
kind. A gather
template logs `gather template render failed`. An item template logs nothing:
the kernel prints the item's title as a heading and an unstyled list of its
fields instead. If a page of yours turns into a plain field list, look for an
error in its item template.

A comment template that fails leaves the thread out of the page. The log has an
error naming the template and what went wrong, once per template until the
kernel restarts, and an administrator sees "This site's comment template
failed to render" where the thread would be.

## Step 2: The conference page

Visit a seed conference. Codemotion Roma 2026 is at
`/item/031e0e55-59d2-4f4c-a2e2-81c50bce5b62` on every Ritrovo site. You can also
click any card on `/conferences`, but the seed's Italian conferences are the
ones with speakers.

![A conference page: topic breadcrumb, dates and place, topic pill, speakers](images/part-03/conference-page.png)

Open `docs/tutorial/templates/elements/item--conference.html` beside it and read
down the page:

- **The breadcrumb**, "Home › Web Platform › Codemotion Roma 2026": the
  template builds it from the conference's first topic and the topic tree. It
  carries the class
  `breadcrumb--topics`, and when `page.html` sees that class in the content it
  leaves out the kernel's own breadcrumb, which would say "Home › Upcoming
  Conferences › Codemotion Roma 2026", following the conference's address
  `/conferences/codemotion-roma-2026` up to the gather page at `/conferences`.
- **The title** is `<h1 class="item__title">{{ item.title }}</h1>`.
- **Dates, place and language**: `field_start_date` and `field_end_date`, then
  `field_city` and `field_country`, "Online" when `field_online` is set, and
  `field_language` in capitals as a badge.
- **The CFP badge**: the template works it out from `field_cfp_end_date` and
  today's date: "CFP Open" with the days left, then "CFP Closing" in the last 14
  days, "CFP Urgent" in the last 7, and "CFP Closes Today!".
- **The topic pills** come from the topic terms.
- **The logo**, the description, venue photos, the links "Website ↗" and
  "Submit a Talk ↗", the CFP deadline and a schedule PDF follow, each drawn only
  when the conference has it. A "Similar conferences" link is always there.
  Your Part 1 summaries do not show: the template prints a summary only when it
  is a plain string, and the kernel's form stores it with its text format
  (Part 5, Step 3).
- **Speakers** close the conference's own part of the page. Under it the kernel
  adds a Comments section, which Part 6 sets up.

The logo shows how a file reaches a page. A File field stores only a file's id.
The kernel looks the file up and hands the template its public URL and its media
item's alternative text in `referenced_files`, for files this visitor may fetch:

```text
    {% set logos = referenced_files.field_logo | default(value=[]) %}
    {% if logos %}
    <div class="conf-detail__logo">
        <img src="{{ logos[0].url }}" alt="{{ logos[0].alt | default(value=item.title ~ ' logo') }}" loading="lazy">
    </div>
    {% endif %}
```

When the media item has no alternative text, the template falls back to the
conference title followed by "logo". You see both cases in Step 6.

The template does not print `children`, the string the kernel builds from every
field plus the output of every plugin. Its opening comment explains why: the
string would repeat every field, internal ones included, under the ones the
template already laid out.

## Step 3: Speakers

A speaker is its own content type, `speaker`, with a bio, a headshot and a
website. A conference points at its speakers through one field, from
`demo/config/item_type.conference.yml`:

```yaml
    - field_name: field_speakers
      field_type:
        RecordReference: speaker
      label: Speakers
      cardinality: -1
```

`RecordReference: speaker` means each value is the id of a speaker item.
`cardinality: -1` means a conference may name any number of them.

The speaker page reads the same field backwards. A speaker has no list of
conferences of its own. The kernel finds every item whose reference fields point
at this speaker and hands them to the template as `reverse_references`, grouped
by the type of the item pointing. From
`docs/tutorial/templates/elements/item--speaker.html`:

```text
    {% if reverse_references.conference is defined and reverse_references.conference %}
    <div class="speaker-detail__conferences">
        <h2>Conferences</h2>
        <ul class="speaker-detail__conference-list">
            {% for conf in reverse_references.conference %}
            <li><a href="/item/{{ conf.id }}">{{ conf.title }}</a></li>
```

The comment at the top of that file gives the reason: "One place says who spoke
where, so the two cannot disagree."

Give your own conference a speaker. Sign in as `admin` in your normal window,
open **Content > Content** (`/admin/content`), type `RustConf 2027` in **Title
contains**, click **Filter**, then **Edit RustConf 2027**.

1. Find **Speakers**. Its box says "Search Speaker...".
2. Type `Ada`. After two letters the box looks up speakers, and offers **Ada
   Okonkwo**. Click it.
3. Leave **Move to stage** on "Stay on Live". Stages are Part 4's subject;
   Live is the public one.
4. Click **Save**.

```text
Done: Conference RustConf 2027 has been updated.
```

**Add another** under the field opens a second box, for a second speaker.

Visit `/conferences/rustconf-2027`. The page now ends with "Speakers" and a link
to Ada Okonkwo. Follow it, or visit `/speakers/ada-okonkwo`: under
"Conferences", RustConf 2027 is listed with the four seed conferences she
already spoke at. You changed only the conference.

![A speaker page listing the conferences that name her](images/part-03/speaker-page.png)

`/speakers` lists every speaker, A to Z, 24 to a page. It is the gather
`ritrovo.all_speakers` behind an alias. Each card shows the speaker's initial
instead of a photo, because a gather row carries no URL for a File field, as the
comment in `gather/query--ritrovo.all_speakers.html` says.

## Step 4: Finding a conference

### Filters on the listing

Visit `/conferences`. It is the gather `ritrovo.upcoming_conferences`, from
`demo/config/gather_query.ritrovo.upcoming_conferences.yml`. Its first filter is
fixed, and keeps the listing to conferences that have not started yet:

```yaml
  - exposed: false
    exposed_label: null
    field: fields.field_start_date
    operator: greater_or_equal
    value: current_date
```

The next four are exposed, which means the visitor sets them in the form at the
top of the page: **Topic**, **Country**, **Online Only** and **Language**. The
Topic filter is:

```yaml
  - exposed: true
    exposed_label: Topic
    field: fields.field_topics
    operator: has_tag_or_descendants
    value: null
    widget:
      type: category_select
      category: topics
```

`category_select` draws the topics in use, with their parents, as a select,
indented. Country and Language use `dynamic_options`: the choices are the values
that occur in the conferences, so Country suggests countries as you type. Both
list only what comes from items the visitor may open.

Type `Germany` in **Country** and click **Apply**. The address becomes:

```text
/conferences?fields.field_topics=&fields.field_country=Germany&fields.field_online=&fields.field_language=&op=
```

The form sends every filter, empty or not. Leave out the empty ones and
`/conferences?fields.field_country=Germany` gives the same listing.

![The conference list filtered to Germany](images/part-03/conferences-germany.png)

Each filter is a query parameter named after its field, so a filtered listing is
a link you can share. In the test run:

| Address | Cards |
| :- | :- |
| `/conferences` | 23 |
| `/conferences?fields.field_country=Germany` | 5 |
| `/conferences?fields.field_country=Germany&fields.field_language=de` | 2 |
| `/conferences?fields.field_online=true` | 8 |

The Online Only choice "Yes" sends `true`. Your counts will differ: they depend
on today's date and on what confs.tech holds.

### Topic pages

`has_tag_or_descendants` matches a topic and every topic under it. Pick
**Infrastructure** in the Topic select and the listing includes the DevOps
conferences too, because DevOps sits under Infrastructure in the tree.

The topic pages use the same filter with the topic taken from the address. From
`demo/config/gather_query.ritrovo.by_topic.yml`:

```yaml
  routes:
  - path: /topics/{slug}
    params:
    - segment: slug
      param: topic
      tag_category: topics
```

`tag_category: topics` tells the kernel to turn the slug in the address into the
id of that term in the `topics` category. Visit `/topics/infrastructure`: the
breadcrumb is "Home › Topics › Infrastructure", and in the test run there were 6
cards.

![The Infrastructure topic page, DevOps conferences included](images/part-03/topic-infrastructure.png)

Now visit `/topics/rust`: "No upcoming conferences found for this topic." Your
three conferences from Part 1 have no topics, and the conference form has no
Topics field to give them one. Only the importer tags conferences.

`/topics` itself, the grid of every topic, is a page the kernel draws for the
category named `topics`. It is a flat list with no counts, and no Ritrovo
template draws it.

### Country and city

Two more gathers take the place from the address. From
`demo/config/gather_query.ritrovo.by_city.yml`:

```yaml
  routes:
  - path: /location/{country}/{city}
    params:
    - segment: country
      param: country
    - segment: city
      param: city
```

Each segment fills a filter whose value is `url_arg: country` or
`url_arg: city`, with the operator `equals`. `ritrovo.by_country` does the same
with one segment.

Visit `/location/Germany/Munich`.

![Upcoming conferences in Munich](images/part-03/city-munich.png)

In the test run, `/location/Germany` showed 5 cards and
`/location/Germany/Munich` showed 2. These pages have rough edges:

- The match is exact. `/location/germany` shows nothing.
- Country is free text, and the sources disagree: the seed writes `IT`,
  confs.tech writes `Germany`, `U.S.A.` and `U.K.`, and your Part 1 conferences
  say `United States`. Each spelling is its own listing.
- Nothing on the site links to these pages.
- The line under the heading is the gather's `description`, written for
  developers and shown to visitors. The topic pages show theirs too.

## Step 5: Regions, tiles and menus

### Tiles

A tile is a box placed in a region of the page. Open **Structure > Tiles**
(`/admin/structure/tiles`).

![The tiles screen: the nine tiles grouped by region, and the Speakers tile you add later in this step](images/part-03/tiles-admin.png)

The nine tiles come from `demo/config/tile.*.yml`:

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

The kernel draws four regions, `header`, `navigation`, `sidebar` and `footer`,
and the page template decides where each goes. Ritrovo's `page--front.html`
draws the navigation region as the front page's main list and the sidebar
tiles as a grid under it.

Each tile has visibility rules. The kernel's are:

- `paths` and `paths_exclude`, with `*` as a wildcard. Topic Cloud shows only on
  `/`, the welcome item, `/conferences` and `/topics*`. Conferences This Month
  shows everywhere except `/admin*`.
- `roles`. My Subscriptions has `roles: [authenticated]` (a role's machine name).
- `audience`: `anonymous` or `authenticated`, decided by whether the visitor is
  signed in. Every visitor holds the `anonymous` role, so a role rule
  cannot mean "anonymous only"; this rule can.
- `item_types`: only on a page showing an item of these types.

Compare your two windows. Signed in, the front page shows My Subscriptions and
Ask Ritrovo. In the private window neither appears.

Click **Edit My Subscriptions**. The form has **Show to** (Everyone, Anonymous
visitors only, Signed-in users only) and **Content types**, which set `audience`
and `item_types`. It has no control for `paths`, `paths_exclude` or `roles`. The
kernel keeps those rules when you save, but the form does not show them, so it
says "Show to: Everyone" for a tile that anonymous visitors never see. To read
or change a path or role rule, read the tile's file in `demo/config/` and
import it.

The Region list on the form offers Sidebar, Header, Footer, Content top and
Content bottom. It has no Navigation, and the kernel draws no content top or
bottom region. Do not save the Upcoming conferences tile from this form: it
would move to Sidebar.

### The Search tile and the five data tiles

**Search.** The header shows the word "Search" and no box to type in. The tile's
body in `tile.0193a5a0-0003-7000-8000-000000000004.yml` is a form:

```yaml
config:
  body: |
    <form class="search-form" action="/search" method="get">
      <input type="text" name="q" placeholder="Search conferences..." class="search-form__input" aria-label="Search">
      <button type="submit" class="search-form__button">Search</button>
    </form>
  format: full_html
```

The kernel cleans every `custom_html` body through its text format before it
prints it, `full_html` included, and that cleaning removes `form`, `input` and
`button`. What is left is the button's word. The front page's **Search** button
goes to `/search`, which Part 9 explains.

**The five data tiles.** Conferences This Month, CFPs Closing Soon, Topic Cloud,
Recent Comments and Upcoming conferences show lists from the database, but they
are `custom_html` tiles. `ritrovo_importer` was written to rewrite their
bodies on every cron run, from `plugins/ritrovo_importer/src/tiles.rs`, by SQL of
its own on a table named `tile`. Tiles are items now and that table is gone, so
an importer from before the change logs an error there and the five tiles keep
the text they have.

The comment at the top of `tiles.rs` says this is needed because the kernel's
`gather_query` tile "renders an empty `<div data-query-id>` that nothing ever
fills". That is out of date. On this kernel a `gather_query` tile runs the
gather as the visitor and lists its first rows. Try it with a tile of your own:

1. Click **Add tile**.
2. **Machine name** `sidebar_speakers`, **Label** `Speakers`, **Region**
   Sidebar, **Type** Gather query.
3. **Query ID** `ritrovo.all_speakers`, **Items** `3`.
4. **Weight** `20`, so it comes after Recent Comments. Leave **Show to** on
   Everyone and **Active** ticked.
5. Click **Save**.

Reload the front page in the private window. A Speakers tile lists Ada Okonkwo,
Bruno Sala and Chiara Ferri, each a link to the speaker's page, and a "More"
link to `/speakers`, the gather's canonical URL. The kernel draws it with its
own `elements/tile--gather_query.html`, the template its suggestion falls back
to. The tile has no path rule, so it shows beside every public page, conference
pages included.

![A gather tile of your own, listing three speakers](images/part-03/tile-speakers.png)

This tile changed your database, not a file. Step 7's note on keeping such a
change applies to it too.

### Menus

Open **Structure > Menus** (`/admin/structure/menus`). Two menus have links:
Main navigation with 5 and Footer with 5. **Add menu** makes another; visitors see
it once it has links and a tile of the type **Menu** shows it. Under them, "Plugin-registered navigation" lists
the entries plugins add through `tap_menu`, read-only.

Click **Edit links in Main navigation**.

![The main menu's five links](images/part-03/menu-main.png)

| Title | Path | Weight |
| :- | :- | :- |
| Conferences | `/conferences` | 0 |
| Speakers | `/speakers` | 5 |
| Call for Papers | `/cfps` | 10 |
| Topics | `/topics` | 15 |
| Similar | `/conferences/similar` | 20 |

They come from `demo/config/menu_link.*.yml`. The footer holds About, Contact,
API documentation, Data sources and Privacy. "API documentation" points at
`/api-docs`, which answers "Page not found"; the other four work.

## Step 6: Files and images

Give RustConf 2027 a logo. You need an image file on your machine, a PNG or JPEG
under 10 MB.

1. Open **Edit RustConf 2027** again, from **Content > Content**.
2. Under **Logo**, choose your file with the file button. The upload starts at
   once. When it finishes, a preview of the image and a **Remove** button
   appear.
3. Leave **Move to stage** on "Stay on Live" and click **Save**.

An upload reaches the kernel as a temporary file. Saving the conference attaches
it, and the kernel marks it permanent. Cron deletes a temporary file that
nothing uses after six hours.

Visit `/conferences/rustconf-2027`. The logo sits under the dates and the
badges, above the links. Your file has no alternative text yet, so the template
wrote its fallback. Inspect the logo in the browser's developer tools:

```text
<img src="/files/2026/11/…_logo.png" alt="RustConf 2027 logo" loading="lazy">
```

Your path differs: the kernel files uploads by year and month and gives each a
unique name. View Source writes each `/` in the address as `&#x2F;`, the
template's escaping.

Open **Content > Files** (`/admin/content/files`): "Every uploaded file, with
its details and alternative text." Your file is listed with its type, size,
owner and the Status Permanent. Click **View** followed by your file's name, on
its row.

![A file's page, with its alternative text and details](images/part-03/file-detail.png)

The page shows the file's details: Filename, Media item, Alternative text, MIME
Type, Size, URI, Public URL and more. Saving the conference gave the file a media
item, which holds what the site says about the image. Its **Alternative text** is
"No alt text". Now open **Reports > Accessibility**
(`/admin/reports/accessibility`):

```text
1 image has no text alternative. A screen reader says nothing useful for it, and nothing shows if it fails to load.
```

Under it, a link that reads "Add a text alternative to" followed by your file's
name leads to the edit form of the file's media item. Type a description of the
image in **Alternative text**, such as `RustConf logo`, and click **Save**. Reload the
conference page. The `alt` is now your text, because the template
prefers the media item's alternative text to its fallback. The accessibility report
says "Every image has a text alternative."

### Image styles

The kernel can serve a resized copy of any uploaded image. The plugin
`trovato_image_styles` is enabled on your site and defines three styles:
`thumbnail` (cropped to 100x100), `medium` (500 wide) and `large` (1000 wide). A
style's copy is at:

```text
/files/styles/{style}.{version}/{path}
```

where `{path}` is the part of the file's public URL after `/files/` and
`{version}` is eight letters and digits the kernel works out from the style's
effects. Saving a style changes its version, so every copy gets a new address
and no browser keeps showing the old one. `w` and a width, such as `w400`,
gives a copy that wide without defining a style. The address without a version,
`/files/styles/thumbnail/{path}`, still works for now. A copy keeps the
original's format (a PNG stays a PNG) unless the style names another.

The plugin also defines image sets, lists of widths and formats a page offers a
browser, which picks the smallest that fills the space: `card`, `hero`,
`thumbnail` and `content`. Both are edited at **Configuration > Image styles**
(`/admin/config/image-styles`), where a style's page previews it on the newest
image on the site. Ritrovo's templates use no style. Every image an image look
draws is a `<picture>` from its lens's set, and in a template of your own the
kernel's `responsive_image` filter writes the same markup:
`{{ file | responsive_image(alt="Logo", set="card") | safe }}`.

## Step 7: The front page

The site's front page is a setting, `site_front_page`. Ritrovo sets it in
`demo/config/variable.site_front_page.yml`:

```yaml
key: site_front_page
value: /item/7c1d4c55-2d39-4b4a-9a3e-0b1f6a2c9e06
```

That item is the seed page "Find your next conference". Its body is the
introduction you saw at the top of `/`. Because it is an item,
`page--item--7c1d….html` draws it with `page--front.html` (Step 1), which puts
the intro first, then the navigation region's Upcoming conferences, then the
sidebar tiles as a grid.

The same setting is on **Configuration > Site settings** (`/admin/config/site`),
in the **Front page** section, as **Default front page**:

> Any path on this site: an item, a gather listing, a plugin route, or an alias
> of one (e.g., /blog or /conferences). / shows exactly what that path shows,
> with no redirect. The path must resolve when you save. Leave empty for the
> promoted items listing.

![The front page setting](images/part-03/site-settings.png)

Try it. Set it to `/conferences` and click **Save settings**:

```text
Done: Settings saved successfully.
```

The page also warns that the session cookie is not Secure. That is
`COOKIE_SECURE=never` from Part 1, and Part 8 explains it.

Reload `/` in the private window. It shows "Upcoming Conferences", the full
listing with its filters, at the address `/`. The front page layout is gone,
because the path is no longer the welcome item. Set it to `/no/such/path` and
the form refuses:

```text
Front page /no/such/path does not resolve: this site answers 404 Not Found there.
```

Put it back to `/item/7c1d4c55-2d39-4b4a-9a3e-0b1f6a2c9e06` and save. The
comments in `variable.site_front_page.yml` and `page--front.html` say that a
front page other than an item is answered with a redirect. This kernel serves
it in place, as you saw.

A change on this form, like your speaker tile, lives in your database. The
next `config import` of `demo/config` puts `site_front_page` back to what the
file says. To keep a change, keep it in a config file of your own and import
that.

For pages, the bundled blog, a front page and menus on a site with no plugins,
see [Building your first site](../building-your-first-site.md).

![The front page with the Speakers tile, taken at the end of the tutorial: no Comments section, and Part 6's comments under Recent Comments](images/part-03/front-page-final.png)

> **Do it this way.** Make every list a gather, and show it in a region with a
> `gather_query` tile, not a body rewritten by cron. Give each thing a template
> by its suggestion name, and keep markup in templates, not in config ([Part 10:
> tiles, gathers and
> templates](part-10-best-practices.md#tiles-gathers-and-templates)).

[Part 4](part-04-editorial-engine.md) puts people and stages between the
importer and the public: nothing goes Live until someone checks it.
