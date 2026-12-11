# Part 4: The editorial engine

At the end of Part 2 thousands of conferences sat on Incoming, where no visitor
can see them. Now you give the site people with different jobs: an editor who
checks a conference and moves it on, and a publisher who decides
what goes public. You move a conference from Incoming to Live by those two
people, and you set the site up so an editor's fix to a public conference waits
as a draft until the publisher has read it. Every change leaves a revision you
can compare and revert, and an entry in the audit log.

| | |
| :- | :- |
| You need | Part 2 finished (Part 3 is not needed for this part) |
| Kernel | `ghcr.io/jeremyandrews/trovato:nightly-cad74d6` |
| Ritrovo | `jeremyandrews/ritrovo` at `f48b9a10ea42b81746d2665500c578d8345ec7a1` |
| Time | about 40 minutes |

You switch between four accounts in this part. Sign-in is limited to five
attempts a minute from one address, so a sixth quick sign-in answers "Too many
requests" and asks you to wait 60 seconds. Use a separate browser profile (or
a different browser) for each account, and keep one private window, signed in
as nobody, for the visitor.

## Step 1: People and roles

Sign in as `admin` and open **People > Users** (`/admin/people`), then **Add
user** (`/admin/people/add`). Create the first account:

| Field | Value |
| :- | :- |
| Username | `editor_alice` |
| Email | `editor_alice@ritrovo.example` |
| Password | `ritrovo-editor-demo` |
| Active | ticked |
| Roles | `editor` |

Click **Create user**. The users list opens with the new row, status Active.
There is no confirmation message. The kernel creates the account active even if
you leave **Active** unticked, so to block an account, edit it after you create
it.

![The add-user form, with one checkbox per role](images/part-04/people-add.png)

The passwords are the ones Ritrovo's `scripts/demo-users.sh` gives its demo
accounts. Create `publisher_bob` (`ritrovo-publisher-demo`) and `viewer_carol`
(`ritrovo-viewer-demo`) the same way, with no role ticked. Then give each a role
two other ways, so you have seen all three.

For Bob, use the account's edit form: click **Edit publisher_bob** in the list,
tick **publisher**, and click **Save changes**.

For Carol, use the command line:

```bash
docker exec ritrovo-kernel ./trovato user role-add viewer_carol viewer
```

```text
User 'viewer_carol' now has role 'viewer'.
Running servers have dropped their cached copies; the next request reads the database.
```

`./trovato user roles viewer_carol` lists a user's roles. All three ways write
the same row, and the audit log records each (Step 6).

![The users list with the three new accounts, all Active, and attendee_dan, who signs up in Part 6](images/part-04/people-list.png)

The roles came from Ritrovo's configuration in Part 2, one file per role in
`demo/config/`. **People > Roles** (`/admin/people/roles`) lists them with a
count of permissions and members: `editor` 13, `publisher` 17, `viewer` 2.

![The roles page as it ends up once Step 4 and later parts add permissions: each role's permission and member counts](images/part-04/roles.png)

The editor role holds `edit any content` but not
`publish content`. The publisher role adds the permissions that make something
public or remove it:

```yaml
id: 0193a5a0-0002-7000-8000-000000000003
name: publisher
created: "2026-01-01T00:00:00Z"
permissions:
- access administration pages
- administer comments
- access content
- search content
- create content
- edit own content
- edit any content
- delete any content
- publish content
- access files
- administer files
- administer categories
- use filtered_html
- use ai assistant
- view ai usage
- use full_html
- view own profile
```

The viewer holds `access content` and `search content`, the same as a visitor.

**People > Permissions** (`/admin/people/permissions`) is the whole grid: one
row per permission, one column per role. The **Declared by** column says where
each permission comes from: "Kernel", or the plugin that declares it in its
`tap_perm`, such as `ritrovo_access` or `trovato_content_locking`. Saving the
grid changes only the rows it shows.

![The top of the permission grid as it is after Step 4: the Declared by column and one column per role, editor, publisher and viewer among them](images/part-04/permissions.png)

The comments at the top of Ritrovo's `editor`, `publisher` and `viewer` role
files say no role can hold a plugin's permission, because the kernel does not
dispatch `tap_perm`. That is out of date: the grid lists them, and a role can be
granted any of them.

For someone who may change permissions, such as `admin`, every admin page has a
**Who can do this?** link at the foot. It names the
permission the page needs and the roles that hold it. For the permission grid
it says that the page needs "administer users" and that no role holds it, so
only site administrators may open it.

![Who can do this? for the permission grid](images/part-04/who-can.png)

None of these roles can create a conference with the kernel's own add form.
That needs `create conference content`, a permission `ritrovo_importer`
declares and no Ritrovo role holds, so only the administrator can. People send
conferences in through Ritrovo's submission form instead, in Part 5.

## Step 2: Stages

Open **Configuration > Stages** (`/admin/structure/stages`):

![The four stages, with the number of items on each](images/part-04/stages.png)

| Label | Visibility | Weight | In use by |
| :- | :- | :- | :- |
| Incoming | internal | 0 | about 5,650 items |
| Curated | internal | 5 | 6 items |
| Legal Review | internal | 7 | nothing |
| Live | public | 10 | the rest, plus aliases, menu links and tiles |

A stage is where an item sits in the editorial flow. Live is the one public
stage. An internal stage is visible only to signed-in people the site lets in.

Try it. On `/admin/content`, type `Garden City RubyConf` in **Title contains**,
click **Filter**, and click its title. The title opens the edit form; click the
form's **View** tab. It is an imported conference from 2015, on Incoming. Copy
the address, now `/item/` and an id, and open it in a private window: "Page not
found". The kernel answers 404 rather than 403, so a visitor cannot tell an
unpublished conference from one that was never there.

Open the same address as `viewer_carol`: also not found. As `editor_alice` or
`publisher_bob` it opens. The kernel decides in this order:

1. An administrator sees everything.
2. A visitor who is not signed in never sees an item on an internal stage.
3. A published item on Live is visible to anyone with `access content`.
4. Otherwise the plugins have their say. Ritrovo's `ritrovo_access` lets
   anyone holding `edit any content` see Incoming and Curated, and refuses
   everyone else.

An item's published flag and its stage are separate. Every imported conference
is published; the stage is what keeps Incoming private.

## Step 3: The workflow

One variable sets which stage an item may move to, and who may move it:
`demo/config/variable.workflow.editorial.yml`:

```yaml
key: workflow.editorial
value:
  transitions:
    - from: incoming
      to: curated
      permission: "edit any content"
      label: "Promote to Curated"
    - from: curated
      to: live
      permission: "publish content"
      label: "Publish"
    - from: live
      to: curated
      permission: "publish content"
      label: "Unpublish to Curated"
    - from: curated
      to: incoming
      permission: "edit any content"
      label: "Demote to Incoming"
```

The kernel enforces it. A user may move an item only along a transition whose
permission they hold, and an administrator may move anything anywhere. Nothing
goes from Incoming straight to Live, and no transition reaches Legal Review, so
only the administrator can put an item there.

### Alice promotes

Sign in as `editor_alice` and open **Content > Content** (`/admin/content`).
Filter on `Garden City RubyConf` again and tick its row. Alice's **Bulk action**
list offers one action, **Move selected to stage**. Choose it, choose
**Curated** as the target stage, and click **Apply**:

```text
Done: 1 item moved.
```

![Alice's content list: the only bulk action she has is Move selected to stage](images/part-04/content-move-alice.png)

After a bulk action the list forgets its filter. Try a move she may not make:
filter on `Garden City RubyConf` again, tick it and move it to **Live**.

```text
Error: 0 items moved. Failed: 1.
```

The message does not say why: Curated to Live needs `publish content`, and Alice
does not hold it.

### Bob publishes

An open edit form locks its item for three minutes (Step 5), so close a form you
do not save before another account opens the same item.

Sign in as `publisher_bob`, find the conference, and click **Edit Garden City
RubyConf**. Near the foot of the form, **Move to stage** offers what Bob may do
from Curated: **Stay on Curated**, **Incoming** or **Live**. Choose **Live** and
click **Save**.

![Move to stage on Bob's edit form for a Curated conference: Stay on Curated, Incoming and Live](images/part-04/edit-move-bob.png)

```text
Done: Conference Garden City RubyConf has been updated.
```

Reload the private window: the conference page now opens for a visitor. It does
not appear on `/conferences`, because that list shows upcoming conferences and
this one was in 2015.

Alice's form differs. On a Curated conference she sees **Stay on Curated** and
**Incoming**; on a Live one there is no **Move to stage** at all, because no
transition out of Live is hers. The edit form and the bulk action make the same
check, and each move writes a revision and an audit entry like any other save.

### Ritrovo's editorial screen

Ritrovo has a screen of its own for this, at `/admin/content/editorial`. Open
it as Bob and click the **Curated** tab:

![Ritrovo's editorial queue as Bob, on the Curated tab](images/part-04/editorial-bob.png)

It is a plain page with tabs per stage, a checkbox per conference and one button
per move the viewer may make. It is not linked from the admin menu. You will
not use it, because of what it leaves out:

- It lists the first 50 conferences on a stage, oldest start date first, with
  no pager and no search. On Incoming that is always the same 2015 conferences,
  so anything newer cannot be reached from it.
- It changes the stage with a direct `UPDATE` on the item table, so a move there
  writes no revision and no audit entry, and never changes the published flag.
  A conference that is not published (Part 5's submissions) stays invisible
  after "Publish to Live".

Its footnote about the kernel not dispatching `tap_perm` is out of date too.
The bulk action and the edit form you used above reach every conference and
write a revision and an audit entry for each move.

Ritrovo's `docker-compose.demo.yml` sets `CACHE_TTL_ITEMS=10` so that a move on
this screen shows at once, a reason that no longer holds: at this kernel a
plugin's SQL write to the item table makes every server drop its cached items
within a quarter of a second.

## Step 4: Fix a typo safely

### Every save is live

Sign in as Alice, find `RustConf 2027` on `/admin/content` (one of your three
conferences from Part 1) and click **Edit RustConf 2027**. Change **City** from
`Portland` to `Portland, Oregno`, with the typo. In **Revision log message**
type `City: add the state`, then click **Save**.

Load `/conferences/rustconf-2027` in the private window: the typo is already
public. On this site, an editor's save goes straight to visitors.

### Compare and revert

Open the conference's **Revisions** tab (`/item/{id}/revisions`):

![The revision history as it ends up after this part: every save of it, newest first, the Part 1 save at the bottom](images/part-04/revisions.png)

Each row is one save, newest first, with its date, author, title and log
message. Alice's reads "City: add the state". If you did Part 3, its two saves
(the speaker and the logo) are under hers, and the Part 1 save, "Created via
admin UI", is at the bottom. The two radio columns pick two revisions; click
**Compare selected**:

![Compare revisions: the City row, Portland removed and the new value added](images/part-04/compare.png)

The comparison shows each field that changed, the old value marked removed and
the new one added, and counts the fields that did not change.

Go back to the history and click **Revert to the revision of …** on the row
under Alice's, the last save before the typo. It acts at once, with no
confirmation and no message. A new row appears on
top whose log reads `Reverted to revision` and the id of the one you picked,
and the private window shows `Portland` again. A revert is a new save: the
history keeps the typo, the fix and the revert.

Imported conferences have no first revision, because the importer writes them
with SQL. The first edit of one leaves nothing to revert to, so the
history cannot bring back its original values.

### Turn on content moderation

The kernel can keep an edit to a public item away from visitors until someone
publishes it. This is content moderation, and you switch it on per content
type.

As `admin`, open **Structure > Content types**, edit **Conference**, and in
**Publishing options** tick **Moderate content of this type**:

> Items move between Draft, Published and Archived by transitions each role is
> granted (use editorial transition …). A draft saved over a published item
> waits beside it: visitors keep seeing the published version until the draft
> is published.

Click **Save content type**. No Ritrovo role holds a moderation permission yet,
and without one an editor cannot save a conference at all. Open **People >
Permissions** and tick these boxes, then click **Save permissions**:

| Permission | editor | publisher |
| :- | :- | :- |
| `use editorial transition create_new_draft` | ✓ | ✓ |
| `use editorial transition publish` | | ✓ |
| `view latest version` | ✓ | ✓ |

`create_new_draft` lets a role save a draft, `publish` lets it make a draft the
version visitors see, and `view latest version` lets it read a draft that is
ahead of the published version.

Separately, the content type's own edit screen (**Structure**, **Content
types**, then the type) has a **Visibility** fieldset with one more box, **Items of
this type have their own page**, on by default. A type exists whose items are
never meant to answer at their own address, only to be embedded in another
page, referenced from one, or listed in a Gather: a speaker's bio, say, shown
on every session it is attached to but with no page of its own. Untick the
box and an item of that type answers "Page not found" to a visitor at its own
address, is left out of the sitemap, and is left out of search, while it still
shows up everywhere else it is used. An administrator who opens the item's
own address directly still sees it, with a warning explaining why an ordinary
visitor would not.

Moderation and stages are separate. A stage says where a conference is in the
flow; moderation says which saved version of it visitors see.

### Alice saves a draft

As Alice, edit `RustConf 2027` again. The form has a new **Moderation state**
box: "Current state: Published", and **Change to** offers only **Draft**. Set
**City** to `Portland, Oregon`, type `City: add the state` as the log message,
and click **Save**.

The private window still shows `Portland`. The kernel saves Alice's change
beside the published version, not over it. She can read it at
`/item/{id}/latest`:

![The latest version: a draft ahead of the published one](images/part-04/latest.png)

> This draft is ahead of the published version of RustConf 2027, which
> visitors see.

### Bob publishes it

As Bob, open **Content > Moderated content** (`/admin/content/moderated`). It
lists every item with a newer version waiting:

![Moderated content: RustConf 2027, Draft (ahead of the published version)](images/part-04/moderated.png)

Click **Revisions of RustConf 2027**. The top row is Alice's draft, marked
**Draft**; **Compare selected** shows her change against what visitors see.
Then go back to **Moderated content** and click **Edit RustConf 2027**. The form
opens on the draft, with the new city. Its
**Moderation state** box says "Current state: Draft" and offers **Draft** and
**Published**. Choose **Published**, leave **Move to stage** on **Stay on
Live**, type a log message, and click **Save**.

The private window now shows `Portland, Oregon`. The history shows all of it:
Alice's draft, Bob's publish, each with its author and log message.

Under moderation a revert is a save like any other. When Alice reverts, the
revert becomes a draft that waits for Bob; when Bob reverts, it is public at
once.

### What moderation changes for moves

Every imported conference is published. Once conferences are moderated, the
kernel saves Alice's move of a published conference as a draft, and the
conference stays on its stage, though the message still says "Done: 1 item
moved." The move you made in Step 3 came before moderation. From here on, Bob
moves published conferences. Alice's moves of an unpublished conference, such
as a submission in Part 5, still work.

## Step 5: Keep editors from colliding

### Content locking

The kernel's `trovato_content_locking` plugin is on by default. Open a
conference's edit form as Alice, and then, while hers is still open, the same
form as Bob. Bob sees:

```text
Warning: editor_alice is editing this item. A save made now is refused until they finish, or until their lock lapses at 00:50 UTC if they stop editing.
```

The time is when Alice's lock runs out, so yours differs.

![Bob's edit form while Alice holds the lock](images/part-04/lock-bob.png)

If Bob saves anyway, the form comes back with "Another editor is editing this
item. Your changes were not saved; try again when they have finished, or break
their lock." A lock lasts three minutes and the open form renews it while it
stays open. Alice's save releases it. Breaking a lock needs `break content
lock`, which no Ritrovo role holds. An editor who opens a form and walks away
blocks everyone else for three minutes, so close a form you are not going to
save.

### Scheduled publishing

The kernel's `trovato_scheduled_publishing` plugin is on too, but it does not
fit Ritrovo. It publishes an item whose fields hold `field_publish_on` as a Unix
timestamp, and it unpublishes one that holds `field_unpublish_on`. It changes
the published flag, not the stage, and Ritrovo publishes by stage. The plugin
registers a **Scheduled** entry, which **Structure > Menus** lists under
"Plugin-registered navigation", and its address, `/admin/content/scheduled`,
opens a table of every item with a publish or an unpublish date, ordered by the
publish date and then the unpublish date, with its title, type, status, both
dates and when it last changed. Only a holder of `schedule publishing` may open
it, and each row still follows the item access rules, so an unpublished title
shows only to someone who may view it. For a holder of that permission the item
add and edit forms carry a "Publishing schedule" group with the two dates, so
nothing needs adding to a type. Keep the items you schedule on Live, since the
plugin changes the published flag and not the stage.

## Step 6: Who did what

As `admin`, open **Reports > Audit log** (`/admin/reports/audit`). Only an
administrator can: the page needs `view audit log`, which no Ritrovo role
holds.

![This part's rows in the audit log: Bob's publish and Alice's draft with moderation_state=draft on top, then the moderation permissions, the saves and moves, and the three accounts with their roles](images/part-04/audit.png)

Each row has a time, a user, an action, a type and id, the address it came
from and details. You find the three accounts and their roles from Step 1,
Alice's and Bob's saves, the bulk moves, and Alice's draft with
`moderation_state=draft` in its details.

The log records a stage move as action `update` on type `item`, with the title,
type and status in its details but not the stage. It records nothing a plugin
writes with SQL: the importer, a move on Ritrovo's editorial screen, and a
submission from Part 5's form. A plugin's own warnings go to **Reports > Recent
log messages** (`/admin/reports/log`, headed "Site log") instead.

> **Do it this way.** Split promoting from publishing across two roles, and move
> items by workflow transitions with the kernel's tools, which write a revision
> and an audit entry ([Part 10: stages](part-10-best-practices.md#stages),
> [roles](part-10-best-practices.md#roles)). Moderate a public type, so an
> editor's change waits for a publisher.

[Part 5](part-05-forms-and-input.md) lets organisers send in their own
conferences, which arrive on Incoming and go through this same flow.
