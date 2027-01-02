# Part 5: Forms and user input

In Part 4 you built the path a conference takes to go public. Now organisers
send in their own conferences through a form Ritrovo serves. A
submission arrives on Incoming, waits for an editor, and goes through Part 4's
flow to Live. Speakers get a list of calls for papers that are still open, and
each conference page counts down the days to its deadline.

| | |
| :- | :- |
| You need | Part 4 finished, with the three accounts and content moderation on for conferences |
| Kernel | `ghcr.io/jeremyandrews/trovato:nightly-cad74d6` |
| Ritrovo | `jeremyandrews/ritrovo` at `f48b9a10ea42b81746d2665500c578d8345ec7a1` |
| Time | about 30 minutes |

## Step 1: The submission form

Sign in as `viewer_carol`. The account links sit on a second header row, under
the brand. The row starts with **Submit a Conference**, which links to
`/conferences/submit`, then **Your profile** and **Account**. The
`ritrovo_forms` plugin serves this page. It registers the route in its
`tap_menu` and answers it in its `tap_api`, and it asks for the permission
`create content`:

```rust
const SUBMITTER: &str = "create content";
```

Ritrovo grants `create content` to every signed-in account, so anyone with an
account can submit. A visitor who is not signed in gets "Access denied" with a
sign-in form.

The form has three steps. Step 1, **The conference**, asks for **Conference
name**, **Website**, **Start date**, **End date**, **City**, **Country** and
**This conference is online**:

![Submit a Conference, step 1 of 3](images/part-05/submit-step1.png)

Fill it in:

| Field | Value |
| :- | :- |
| Conference name | `Trieste Rust Day 2027` |
| Website | `https://example.com/trieste-rust` |
| Start date | `2027-05-08` |
| End date | `2027-05-10` |
| City | `Trieste` |
| Country | `Italy` |

The browser checks the required fields and the address before it sends
anything. Click **Continue** with the step empty and the browser stops at
**Conference name**. The plugin checks them again on the server, because a
request need not come from the browser at all. A request sent past the
browser's check comes back with a list at the top:

![Step 1 sent past the browser's check: the server's error list](images/part-05/submit-errors.png)

```text
Give the conference a name.
Give the conference a start date.
Give the conference a end date.
Give a country, or mark the conference as online.
```

The plugin also refuses an address with no `http://` or `https://`, and an end
date before the start date. Click **Continue**.

Step 2, **Call for papers and description**, asks for **Call for papers
address**, **Call for papers closes** and **Description** ("Plain text. A blank
line starts a new paragraph."). Enter `https://example.com/trieste-rust/cfp`, a
closing date of `2027-06-01`, after the conference ends, and a description of
two paragraphs, `First paragraph.` and `Second paragraph.` with a blank line
between them. Click **Review**:

```text
The call for papers closes after the conference ends. A CFP cannot close after the event it is for.
```

![Step 2 refusing a call for papers that closes after the conference](images/part-05/submit-step2.png)

Change the closing date to `2027-03-01` and click **Review** again. Step 3
shows what you entered, with the description escaped as plain text, and a note
on what the form cannot take: a logo, and topics. No form on this site sets
topics (Part 3, Step 4). An editor can add the logo from the edit form, but only
after typing the description again in its block editor (see "Bob makes it
public" in Step 2 below).

![Step 3: the review table](images/part-05/submit-review.png)

Click **Submit this conference**:

> Thank you. Trieste Rust Day 2027 has been sent to the editors. It is not on
> the site yet. Every submission arrives on the Incoming stage and is read by an
> editor before it is published, so it will not appear in the conference
> listing, or in search, until one of them has reviewed it. Nobody will chase
> you for more detail: if something is missing, an editor fills it in.

![The thank-you page](images/part-05/submit-thanks.png)

Each step's form carries a hidden `_token`, the session's CSRF token. The kernel
checks it before the request reaches the plugin: it refuses a post with a wrong
or missing token with 403 and a message that starts "Invalid or missing CSRF
token", and the plugin never sees it. The kernel's own forms carry a form build
id as well; a plugin route like this one carries the token only.

## Step 2: Where it lands

The plugin writes the row itself rather than through the kernel's save path
(see "Thank you" above: the submission arrived on Incoming, unpublished), so
it carries no revision and no audit entry, and its description is stored as a
plain string rather than through the block editor's structured format
(Alice's view, below, shows what that means for how it renders).

Carol cannot see what she sent: `/item/{id}` is "Page not found" for her,
because Incoming is internal.

### Alice finds it and promotes it

Sign in as `editor_alice` and open **Content > Content** (`/admin/content`). The
list is sorted by last update, so the submission is the top row, author
`viewer_carol`, status **Unpublished**. Ritrovo's editorial screen would not
show it: it lists the oldest 50 conferences on Incoming.

![The content list as Alice: the submission on top, Unpublished](images/part-05/content-submission.png)

Its title opens the edit form, which you do not save for a submission ("Bob
makes it public" says why). Click the form's **View** tab instead: Alice sees
the conference page with the description, and the call for papers badge
(Step 4). The description is escaped text in one paragraph: the page does not
split it at the blank line.

![The submission as Alice sees it](images/part-05/submission-alice.png)

Back on **Content > Content**, tick its row, choose **Move selected to stage**,
target **Curated**, and click **Apply**: "Done: 1 item moved." This move works
under moderation, because the submission is not published.

### Bob makes it public

Sign in as `publisher_bob`, open **Content > Content**, filter on the title and
tick the row. Two bulk actions, each with **Apply**:

1. **Move selected to stage**, target **Live**: "Done: 1 item moved." The list
   forgets its filter after each action, so filter and tick the row again.
2. **Publish selected**: "Done: 1 item published."

The conference needs both, because a stage and the published flag are separate
(Part 4, Step 2): on Live but unpublished, it is still "Page not found" to a
visitor. Open its address in a private window: it is public now, and it is on
`/cfps`.

Use the bulk actions here, not the edit form. The description field on the edit
form is a block editor, and it cannot read the plain string `ritrovo_forms`
stores: it opens empty, and saving the form erases the description. Until you
have typed the description again in the block editor, do not save a submitted
conference from its edit form.

Ritrovo's editorial screen is no substitute (Part 4, Step 3): its **Publish to
Live** leaves the published flag alone.

## Step 3: Rich text

A conference's **Description** is a Blocks field: a list of blocks, each a
paragraph, heading, list, quote, code, image or delimiter from the + menu, or
an embed, made by pasting a YouTube or Vimeo link. Open any
conference's edit form: the field is an editor with "Start writing or click +
to add a block...".

![The Description field's block editor](images/part-05/blocks-widget.png)

The editor's scripts are served by the site itself, from
`static/js/vendor/editorjs/`, so it works on a machine with no network. The
editor saves what you type as JSON:

```json
[{"type":"paragraph","weight":0,"data":{"text":"Appdevcon is a typed paragraph."}}]
```

and the conference page renders each block, a paragraph as `<p>`. The kernel
checks each block when you save. It refuses a block with HTML it would have to
clean, and shows a message under the field. It does not clean the block and
save it.

Two parts of the editor need the kernel's `trovato_block_editor` plugin: the
Image block's upload, and the editor's preview. The plugin is off. Turn it on
and restart, because a plugin enabled from the command line starts working on
the server's next start:

```bash
docker exec ritrovo-kernel ./trovato plugin enable trovato_block_editor
docker restart ritrovo-kernel
```

```text
Plugin 'trovato_block_editor' enabled.
Note: if the server is running, restart it for CLI changes to take effect.
Running servers have dropped their cached copies; the next request reads the database.
```

**Extend** shows the same rule: "Changes take effect when the server restarts
(all servers, if more than one)."

Rich text in the other fields goes through a text format. As `admin`, open
**Configuration > Text formats** (`/admin/config/formats`):

![Text formats, with the tags Filtered HTML keeps](images/part-05/formats.png)

| Format | What it does | Roles |
| :- | :- | :- |
| Filtered HTML | Limit to allowed tags | authenticated user, editor, publisher |
| Full HTML | Trusted HTML (scripts and event handlers removed) | publisher |
| Plain Text | Escape all HTML | every role |

Filtered HTML keeps the tags in its list, such as `<p>`, `<a>`, `<strong>`,
headings, lists, tables and `<img>`, and on them only these attributes: `href`,
`title` and `target` on a link, `src`, `alt`, `title`, `width` and `height` on
an image, and `colspan` and `rowspan` on a table cell. `<span>` and `<div>` are
kept too, and a highlighted code block keeps its classes and no others:
`language-*` and `hljs` on `<code>`, `language-*` on `<pre>` and `hljs-*` on
`<span>`. A format lists such values in Allowed attributes, one tag per line,
with a trailing wildcard: `code: class="language-* hljs"`. An attribute
listed with no values keeps any value. Every link gets
`rel="noopener noreferrer"`. An editor chooses a format in the **Text format**
select under a long text field; on a conference that is **Summary**. Blocks do
not use a text format: the kernel checks block text against its own fixed list.

### Rich text editor

A long text field is edited either in a plain text box, where you write the
HTML yourself, or in the rich text editor, where you see headings, lists and
links as they will look. The choice is the field's own: open **Structure >
Content types**, choose **Manage fields** on the type, edit the field and set
**How people edit this field** to **Rich text editor** or **Plain text box**.
A long text field you add starts on the rich text editor, and so do the body
fields of a new site. A field that was there before the editor stays a plain
text box until you change it. Changing it rewrites nothing already saved.

The toolbar is drawn from the text format chosen under the field. A format
whose allowed tags have no `<h2>` shows no **Heading 2** button; one that
allows only `<p>` and `<a href>` shows **Link** and nothing else. To take a
button away from editors, take its tag out of the format. **Open in a new
tab** is offered for a link only when the format allows `target` on it.
Choosing Plain Text or Markdown under the field puts the text box back, with
the text as it is.

What is saved is the same HTML as before, in the same place, and the format
cleans it on the server when the page is shown, as it always did. The editor
is a way to write HTML, not a safeguard.

The text box stays in two more cases:

- The text holds HTML that the format keeps and the editor cannot write, such
  as an image, a table, a code block or an `<h1>`. A line under the field says
  so, and nothing is lost.
- The browser runs no JavaScript, or the script fails to load.

Definition lists and the `id` of a heading are kept through an edit where the
format allows them, though the toolbar makes neither. The translation page of
a field that uses the editor has it too, with the format of the original.

From the keyboard, Tab reaches the toolbar as one stop, the arrow keys, Home
and End move along it, and Tab goes on to the text. Ctrl+B, Ctrl+I and Ctrl+K
(Command on a Mac) make bold, italic and a link.

Ritrovo's conference template prints a Summary only when it is a plain string.
One saved through the kernel's form is stored with its format, so it does not
show on the conference page.

## Step 4: Calls for papers

### The list

Open `/cfps` as a visitor. It is a gather,
`demo/config/gather_query.ritrovo.open_cfps.yml`:

```yaml
  filters:
  - exposed: false
    exposed_label: null
    field: fields.field_cfp_end_date
    operator: greater_or_equal
    value: current_date
  - exposed: false
    exposed_label: null
    field: fields.field_cfp_url
    operator: is_not_null
    value: null
  includes: {}
  item_type: conference
  relationships: []
  sorts:
  - direction: asc
    field: fields.field_cfp_end_date
    nulls: last
  stage_aware: true
```

It lists conferences whose call for papers has an address and has not closed,
soonest deadline first. `stage_aware: true` makes it show what the viewer may
see, so a visitor sees Live only.

![Open CFPs: your submission, then RustConf 2027](images/part-05/cfps.png)

The list is short: your RustConf 2027 from Part 1 and the submission you
published. Most imported conferences are past or have no call for papers, and
those that do are on Curated. Bob can move a Curated conference to Live to add
it.

### The countdown badge

Open the submission's page. Under the title:

```text
CFP Open — 92 days left
```

The number is the days to the closing date, so yours will differ. With 14 days
or fewer the badge reads "CFP Closing", with 7 or fewer "CFP Urgent", and on
the last day "CFP Closes Today!".

![A conference page with its CFP badge](images/part-05/cfp-badge.png)

The `ritrovo_cfp` plugin makes this badge in its `tap_item_view`, which adds
markup to an item's page. That output arrives in a part of the page Ritrovo's
conference template does not print, so
`docs/tutorial/templates/elements/item--conference.html` draws the badge you see
again, with the same rule.

### The date check that only logs

`ritrovo_cfp` also checks, on every save, that a call for papers does not close
after its conference ends. As `admin`, edit an imported conference that has a
call for papers, such as Appdevcon (not your submission: Step 2 says why), and
set its **CFP End Date** after its **End Date**. The save succeeds, and the page
counts down to the wrong date. The only trace is a warning, in **Reports >
Recent log messages** (`/admin/reports/log`):

```text
saving "Appdevcon" anyway: The call for papers closes on 2027-12-31, after the conference ends on 2027-03-18. A CFP cannot close after the event it is for.
```

Put the date back. The check runs in `tap_item_presave`, which can change the
fields of a save but cannot refuse it. The plugin's manifest says why it only
logs:

```toml
    # Checks that a CFP does not close after its conference ends. It can only
    # report: the kernel reads a `fields` object back from this tap, merges it
    # and saves regardless, so no tap can refuse a write
    # (FRICTION.md, G-PRESAVE-CANNOT-REFUSE). The rule is enforced where
    # something is allowed to say no, which is the submission form
    # `ritrovo_forms` serves.
```

That is the refusal you saw in Step 1. A rule that must refuse belongs in a
form's validation. The kernel's item forms run `tap_form_validate`, with form
ids `item_add_conference` and `item_edit_conference`, and a plugin can return
a field error there. `ritrovo_cfp` does not implement it yet, so the kernel
form lets the bad date through.

### CAPTCHA

The submission form is open to every account, and right now anyone can register
one (Part 6 adds approval). The kernel ships `trovato_captcha` for this, and a
new site has it on from kernel 0.107 (the image this tutorial pins is older and
starts with it off). It does nothing until the operator chooses it, with
`SLOT_FORM_HUMAN_CHECK=plugin:trovato_captcha` in the server's environment and a
Cloudflare Turnstile site key and secret key on
`/admin/plugins/trovato_captcha/settings`. From then on the registration, password
reset and contact forms show anonymous visitors the Turnstile widget, and refuse
a submission Cloudflare does not pass ([CAPTCHA](../plugins/captcha.md)). Signed
in visitors are never asked, so it would not guard the submission form, which
needs an account. Ritrovo does not choose it; if your kernel has the plugin on
and you would rather it were off, turn it off:

```bash
docker exec ritrovo-kernel ./trovato plugin disable trovato_captcha
```

Two things stand between a submission and the public site: the sign-in
requirement and Part 4's review.

## Step 5: Kernel form features

The kernel's own add form for a conference is at
`/admin/content/add/conference`. Only `admin` can open it (Part 4, Step 1).
Open it as `admin`:

![The kernel's conference add form, with required markers](images/part-05/item-add.png)

- **Required fields** are marked: **Conference Name**, **Start Date** and **End
  Date**. The browser stops an empty send. A request sent empty past the
  browser's check comes back with "Title is required.", "Start Date is
  required." and "End Date is required.", at the top and under each field.
  The first names the field by its internal name, not its label.
- **Publishing options**: **Promoted to front page** and **Sticky at top of
  lists** for a role with `publish content`, plus **Authored by** and **Authored
  on (UTC)** for one with `administer content`. Conferences have been moderated
  since Part 4, so the **Moderation state** box takes the place of the
  **Published** checkbox. A new item has no **Move to stage**; it lands on the
  default stage, which in Ritrovo's configuration is Live.
- **Preview** shows the item as it will look, without saving it. The content
  type decides whether preview is offered or required, under **Preview before
  submitting** on the type's form; conference has "Preview offered".

Leave the form with **Cancel**.

> **Do it this way.** Put a rule that must say no in a form's validation, not in
> a presave tap, and check on the server what the browser already checked
> ([Part 10: plugins](part-10-best-practices.md#plugins)). Store rich text in
> the field's own format, so the kernel's form can edit it.

[Part 6](part-06-community.md) opens the site to attendees: accounts they make
themselves, comments, and following a conference.
