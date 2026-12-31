# Upgrading

What an operator has to know or do before moving a running site to a newer
version. Only versions that need something are listed; a version that is not
here needs nothing beyond the ordinary upgrade.

Notes for changes not yet released are in [upgrading.d/](upgrading.d/), one file
each. If you run a build of `main` rather than a release, read those as well:
every one of them applies. A release moves them into this file.

Each entry says what changed, who it affects, and how to find out whether that
is you **before** you upgrade.

## Every account has a profile item

**Who this affects:** every site. This change needs no downtime of its own: servers of
the build before it keep working while the new one migrates the database, but for the
two things below.

**Two things to leave until every server runs the new build.** To the build before it a
profile is something its person wrote, so once the database is upgraded, and also after
a rollback to that build:

- **Do not create a site for an existing account.** Where the site would have taken the
  account over, the old build gives it a copy of the account, with the same name and
  address and no password, and the account itself stays on the network.
- **Do not run a `trovato import` that deletes accounts.** The old build refuses the
  file, since the account still has an item, and imports nothing of it. Import it again
  when every server runs the new build.

A site that was made in that time works, and its owner only has no password. Set one
with `trovato user reset-password <user> --site <machine_name>`, or have the person ask
for a new password on the site's own sign in page. The account on the network is a
separate one: delete it if nobody needs it there.

**What changed:** each person's account has one profile, an item that holds what they
say about themselves and how they want to be told of things. The upgrade makes one for
every account there is, 10,000 at a time, and the kernel makes and deletes it with the
account from then on. No page shows its fields yet.

**Check before you upgrade, on the release you run now.** The name `profile` is taken
from this release on, and the upgrade stops at an item type or a group type of your
own with that name. The migrations before it are already in the database then, and
the new release does not start until the rest have run. This finds such a type:

```sql
SELECT 'item type' AS what, 'network' AS owner, i.type, i.label FROM item_type i
WHERE i.type = 'profile' AND COALESCE(to_jsonb(i) ->> 'kind', 'content') = 'content'
UNION ALL
SELECT 'item type', t.machine_name, s.type, s.label FROM site_item_type s
JOIN tenant t ON t.id = s.tenant_id
WHERE s.type = 'profile' AND COALESCE(to_jsonb(s) ->> 'kind', 'content') = 'content'
UNION ALL
SELECT 'group type', COALESCE(t.machine_name, 'network'), g.machine_name, g.label
FROM group_type g LEFT JOIN tenant t ON t.id = g.tenant_id
WHERE g.machine_name = 'profile'
   OR g.config -> 'content_types' @> '[{"item_type": "profile"}]'
UNION ALL
SELECT DISTINCT 'groups with no group type', t.machine_name, i.type, ''
FROM item i JOIN tenant t ON t.id = i.tenant_id
WHERE EXISTS (SELECT 1 FROM group_relationship r WHERE r.group_id = i.id)
  AND NOT EXISTS (SELECT 1 FROM group_type g WHERE g.machine_name = i.type
                  AND (g.tenant_id IS NULL OR g.tenant_id = i.tenant_id))
UNION ALL
SELECT DISTINCT 'items a group type does not list', t.machine_name, i.type, g.machine_name
FROM group_relationship r JOIN item i ON i.id = r.target_id JOIN tenant t ON t.id = i.tenant_id
JOIN item o ON o.id = r.group_id
JOIN group_type g ON g.machine_name = o.type AND (g.tenant_id IS NULL OR g.tenant_id = o.tenant_id)
WHERE r.kind = 'content' AND NOT COALESCE(g.config -> 'content_types', '[]')
      @> jsonb_build_array(jsonb_build_object('item_type', i.type));
```

A group type has the name of the item type of its groups, so the two are renamed
together, by one run of the script, and so is the name in the list of what other group
types hold. Where the main site has a type of the name, one run for the main site
renames the types of that name on the other sites with it, as they are copies of it.

A group type printed with no item type was left behind by an earlier rename, and what
is private in it is open: run the script with the names of that rename. The last two
kinds of line name what follows no group's rules now: groups whose type has no group
type, and items of a type that the group type of their group does not list. Where
several sites renamed such a type, read
[Types renamed to several names](#types-renamed-to-several-names) before you run the
script again. The query says the same after the upgrade.

When this prints nothing, you have nothing to do. Otherwise rename the type with the
script that renames a type `translation`, as [below](#renaming-the-type) in every step,
with `profile` for `translation`: put `profile` in the first `SET LOCAL` line of
[`rename-translation-type.sql`](scripts/upgrade/rename-translation-type.sql), and look
for `"profile"` in what still names the type. If the upgrade has already stopped, do it
then, without the line about `tile` in the query of step 4, and run `trovato migrate`
again.

**Nothing is left for you to do after it.** An account that a server of the previous
release made during the upgrade gets its profile when its person opens their profile
page. To have them all at once, after the last such server has stopped, this makes the
missing ones and may be run again at any time:

```sql
CALL profiles_for_accounts(10000);
```

**If the upgrade seems to stand still while it makes the profiles,** it waits for an
account that another session holds: a program, or somebody's database prompt, that
locked, moved or deleted the account and has not finished. The upgrade holds
nothing meanwhile, and goes on by itself when that session ends. This names every
session another one waits for, and what it did last:

```sql
SELECT DISTINCT held.pid, held.usename, held.application_name, held.state,
       held.xact_start AS open_since, held.query
FROM pg_stat_activity waits
JOIN pg_stat_activity held ON held.pid = ANY (pg_blocking_pids(waits.pid))
WHERE waits.datname = current_database();
```

A state of `idle in transaction` is a session that does nothing: end it in its own
program, or with `SELECT pg_terminate_backend(<pid>);`, which undoes what it had not
committed. Stopping the upgrade instead loses nothing: every 10,000 profiles are
kept as they are made, and the next `trovato migrate` goes on with the accounts that
still have none.

**If the upgrade is stopped while it builds an index**, `idx_item_profile_author` or one
of the four whose names start with `idx_item_no_profile_`, do as for any index of an upgrade: [Upgrades](docs/deployment/upgrades.md) says how.

## Every site has its own item types

**Who this affects:** every install. This upgrade needs **planned downtime**, and
there is no way back without a backup. A single site install looks and works as
before afterwards.

**What to do:**

1. Stop every server and every other `trovato` process of the install (cron,
   queue workers).
2. Back up the database.
3. Migrate (`trovato migrate`, or start one server with `MIGRATE_ON_START`).
4. Start **one** server and wait until it answers. Its first start gives the
   sites their item types, once, before it answers a request. Then start the
   others. Run no other command, `trovato config import` included, before that
   start.

The previous release must not run beside this one, nor on the migrated
database: it reads the main site's types from one table, where a type you
changed is back as shipped, and it would show and save content by the wrong
fields. To go back, restore the backup.

**What changed:** the item types were the network's. A site used them as they
were and could change none, and a change on the main site changed every site at
once. Now each site has its own:

- A site's owner may change every type the site uses, on the site's host. The
  change is that site's alone.
- **A change on the main site no longer reaches the other sites.** If you kept
  sites alike by editing a type on the main site, change it on each site, or
  export the main site's type and import it with `trovato config import --site`.
- A type you write on the main site is no longer on the other sites. A site
  created later gets a copy of it. Give one to a site that exists with
  `trovato site adopt-template <site> item_type <type>`.
- A type that came with the system or a plugin, and that a site has changed, can
  be put back as shipped from its edit page.
- Search field weights and display settings (lenses) are still kept by the
  type's name for the whole install.

**What happens to what you have.** Every site reads after the upgrade the types
it read before. A shipped type nobody edited stays as it is. One you edited is
copied to every site as you left it, and the shipped definition is restored
beneath the copies. A type you wrote on the main site is copied to every existing
site. No item changes. When a plugin that is not one of ours does not declare one
of its types at the first start (it is disabled, did not load, or no longer has
the type), the type is left as it is, and a warning in the log names it.

A type counts as edited when it differs from the one that is shipped. Two
differences do not count: the page type as an earlier release installed it,
without the rich text editor, and a plugin's type as an older version of the
plugin left it. One does count although nobody edited the type. The upgrade that
turns translations into items makes a field translatable where a translation
holds a value of its own in it, and names each such field in its output. That
looks the same as a choice of yours, so every site gets a copy of that type, and
reads it exactly as before.

Search on a site that has types it wrote itself gets better: until now an item
of such a type was found by its title and its main text only, and now by every
searchable field, as anywhere else. The index of those items is built by cron's
queue after the first start, so the results fill in over the next few minutes.
A type of a site that limits who may see its main text is the exception: its
index is built within the first start, so that nobody finds an item by words they
may not read. That start takes longer by about 16 seconds for 100,000 such items,
measured on a developer machine.

**Find out before you upgrade.** `trovato site catalogue` marks the shipped types
you edited as `edited`: each site gets a copy of those. It also marks the page
type of an older install, which gets no copies. This lists the types that
are no plugin's, the ones you wrote among them:

```sql
SELECT type, label FROM item_type WHERE plugin = 'core' ORDER BY type;
```

The migration stops and names the types and sites when it finds an item whose type
its site does not have. No normal use leaves one. This lists them before you
upgrade:

```sql
SELECT i.tenant_id, i.type, count(*) FROM item i
WHERE NOT EXISTS (SELECT 1 FROM item_type t WHERE t.type = i.type)
  AND NOT EXISTS (SELECT 1 FROM site_item_type s
                  WHERE s.tenant_id = i.tenant_id AND s.type = i.type)
GROUP BY 1, 2;
```

Delete such items, or give the site the type, before you upgrade. When the
migration has stopped already, it changed nothing itself, but the migrations
before it in the same run are committed: do the same and run the migrations
again, or restore the backup to go back to the previous release.


## The media library takes `/media` and `/admin/content/media`

**Who this affects:** a site with a page of its own at `/media`, and a site
where someone browses media with `access files` alone.

**What changed:** `/admin/content/media` lists every media item of the site, and
`/media` shows the same list in the site's theme. Both ask `access media
overview`. `/admin/media` redirects to the first.

- An item or a gather page at the address `/media` is no longer reached: the
  media library answers there. Give the page another address before you
  upgrade. A redirect stored for `/media` still sends visitors on, as it did,
  and so hides the library on the site's side; remove it to show the library
  there.
- The older list at `/admin/media` asked `access files`. The upgrade that made
  files media items gave those roles `access media overview` too; a role given
  `access files` since then needs it under **People > Permissions**.
- The upgrade writes the search words of every media item, in batches, and
  builds seven indexes without blocking writes.

**Find out before you upgrade.** This lists the item addresses, redirects and
gather pages at `/media`, of every site:

```sql
SELECT 'item address' AS what, tenant_id, source AS detail
  FROM url_alias WHERE alias = '/media'
UNION ALL
SELECT 'redirect', tenant_id, destination
  FROM redirect WHERE source = '/media'
UNION ALL
SELECT 'gather page', q.tenant_id, q.query_id
  FROM gather_query q,
       jsonb_array_elements(CASE WHEN jsonb_typeof(q.display -> 'routes') = 'array'
                                 THEN q.display -> 'routes' ELSE '[]' END) AS r
  WHERE r ->> 'path' = '/media';
```

## Stored translations of media items and tiles show on the site

**Who this affects:** a site that translates (the content translation plugin is on)
and has a translation of a media item or a tile, made on the translate screen, by a
tool, by an import or by a plugin.

**What changed:** those words were stored, and at most the media item's own page showed
them. Every page that uses the media item or draws the tile shows them now, from the
first page after the upgrade, and nobody is asked first: the name, the alternative text
and the transcript of a media item, and the title and the text of a tile. A draft is not
shown, and a page in the site's own language is as before.

**Look them over before you upgrade.** This lists every such translation, with the
address of its screen. It reads only:

```sql
SELECT i.type, i.title, t.language, t.title AS translated,
       '/admin/content/' || i.id || '/translate/' || t.language AS screen
FROM item_translation t
JOIN item i ON i.id = t.item_id
JOIN item_type ty ON ty.type = i.type
WHERE ty.plugin = 'trovato_media' OR ty.settings ? 'media' OR ty.settings ? 'tile'
ORDER BY 1, 2, 3;
```

No row, nothing to do. Otherwise open each screen in the release you run, correct the
words, or remove the translation if it should not be seen (release 0.107 deletes the
words then, so keep a copy). An alternative text matters
most: a visitor who cannot see the picture has nothing else.

## An item's web address belongs to its revision

**Who this affects:** every site. The upgrade needs downtime: stop every
server of the previous release before the new one migrates the database, and
start none of them again. The previous release would edit an item's Live
address from a stage and would remove the new address claims of every item it
saves.

**What changed:**

- An address changed in a stage answers only in that stage until the stage is
  published; Live keeps the old one meanwhile, and the old one no longer
  answers in the stage. Publishing replaces Live's address, discarding leaves
  it as it was, and undoing a publish brings the old one back.
- A revision records its item's address, so a revert to a revision saved from
  now on restores the address it had. A revert to an older revision keeps the
  current address.
- An address taken by another item, on Live or in any open stage, is refused:
  the item form shows the error on the URL Alias field, the JSON API answers
  its field error with the code `unique`, an import or a config import of it
  fails, and nothing is saved. Before, the item was saved without it. An
  automatic address (pathauto) still takes the next free suffix.
- A translation's address can be changed on Live only, not inside a stage.
- Every address that answered before the upgrade answers after it, an item's
  extra addresses included.

**How to find out whether that is you:** this lists the addresses a stage gave
one item while Live gives them to another. The upgrade keeps both rows, gives
Live the claim, and logs a warning for each; the stage's publish review reports
the conflict as it does today.

```sql
SELECT s.alias, s.language, s.stage_id, s.source AS staged, l.source AS live
FROM url_alias s
JOIN url_alias l ON l.alias = s.alias AND l.language = s.language
                AND l.tenant_id = s.tenant_id
                AND l.stage_id = '0193a5a0-0000-7000-8000-000000000001'
WHERE s.stage_id <> l.stage_id AND s.source <> l.source;
```

**What to do:** plan the downtime. Resolve any conflict listed above in its
stage before or after the upgrade.

## Sites get their own copies of the network's roles

**Who this affects:** a hosted network (`TENANT_RESOLUTION_METHOD=host` or
`header`) with sites. A single site install is not affected. There is no
downtime: the migration only adds two tables (`catalogue_definition` and
`template_origin`), which the previous release never reads, so it may keep
running beside this one while the upgrade rolls out.

**What changed:** a site created from this release on gets its own copy of
each ordinary network role: the roles plugins seed (`category_admin`,
`comment_moderator`, `media_admin`, `redirect_admin`, ...) and the roles you
wrote, each with the permissions a site role may hold of it. Nobody is given
a copy; the site's owner gives it. Existing sites keep exactly the roles they
have. To give an existing site one of the network's roles:

```sh
trovato site adopt-template <site> role <role>
```

Run again, it changes nothing. With `--replace`, a role the site already has of
that name is given the network role's permissions, and the command prints what
it added and what it took away.

Every start now also records what the kernel and the enabled plugins ship (item
types, gathers, text formats) with a hash of each. `trovato site catalogue`
lists them and marks the ones edited on the network. Recording them changes no
definition: an edited gather or text format stays as it is. A plugin's item type
has its label, description and declared fields written again from the plugin at
every start, as before this release, so an edit to those is not kept and the
catalogue then lists the type as shipped.

**Find out before you upgrade.** The roles page of the network,
`/admin/people/roles` on the main site, lists the roles a new site may get a copy
of. It gets none of `anonymous`, `authenticated`, the administrator roles, or a
role named `owner`, `author`, `moderator` or `system`, which every site has of
its own. Of the rest, a copy holds only the permissions a site role may hold,
and a role holding none of those (`oauth_admin`, which holds only `administer
oauth clients`, or a role with no permission) is not copied.

A role you would not want on new sites can be deleted from the network before
you create them; deleting it later changes no site that already has a copy.

## Translations of moderated types go through review

**Who this affects:** a site that has a content type with moderation and translates
its items, by hand or with a plugin. For a type without moderation, read the last point
of the list if a plugin saves translations on your site.

**What changed:** saving a translation of such an item no longer publishes it at once.
The words follow the workflow of the item's type: the first save of a language makes a
draft, and it is on the site when somebody publishes it. The translations you have are
published ones and stay so. On a type without moderation saving publishes as before.

- A translator needs a transition of the workflow besides `translate content`. Without
  one every save is refused.
- **Remove this translation** is there for who may archive.
- A plugin that calls `save-translation` makes a draft the first time. Later saves stay
  in the state the words are in; over published words that the user it acts for may not
  publish, a save makes a draft. `delete-translation` needs the right to archive.
- On a type without moderation an editor can now leave a translation as a draft, by not
  ticking **Published**. A plugin that saves the same language while that draft waits goes
  on with the draft: its words are saved and nothing is published, until somebody saves
  the language with **Published** ticked. The tool `item_translation_save` publishes when it
  is told `published: true`. Without a draft a plugin's save publishes, as before.

**Find out before you upgrade.** The types with moderation, and how many translations
each has:

```sql
SELECT ty.type, ty.label, COALESCE(ty.settings ->> 'moderation_workflow', 'editorial') AS workflow,
       count(t.item_id) AS translations
FROM item_type ty
LEFT JOIN item i ON i.type = ty.type
LEFT JOIN item_translation t ON t.item_id = i.id
WHERE ty.settings ->> 'moderation' = 'true'
GROUP BY 1, 2, 3 ORDER BY 1;
```

No row, nothing to do. Otherwise, the roles that may translate items of those types, with
the transitions of a workflow that each has. Who may edit an item may translate it too,
with a tool or through a plugin, and is in the list:

```sql
SELECT r.name AS role,
       string_agg(p.permission, ', ' ORDER BY p.permission)
           FILTER (WHERE p.permission LIKE 'use % transition %') AS transitions
FROM roles r JOIN role_permissions p ON p.role_id = r.id
GROUP BY r.id, r.name
HAVING bool_or(p.permission IN ('translate content', 'edit any content', 'edit own content')
               OR EXISTS (SELECT 1 FROM item_type ty
                          WHERE ty.settings ->> 'moderation' = 'true'
                            AND p.permission IN ('edit any ' || ty.type, 'edit own ' || ty.type,
                                                 'edit ' || ty.type || ' content')))
ORDER BY 1;
```

A role of a group type that gives `edit` on the group's content lets its holders translate
that content as well. It is not in the list, since the transitions are asked of the roles of
the site.

For each role in it, choose on **Permissions**: `use editorial transition
create_new_draft` (or that of the type's own workflow) lets it save drafts, and
`use editorial transition publish` besides that lets it publish. For a plugin, the
user it acts for needs them; in the background that is the role `system`.

## Tiles are items: planned downtime

**Who this affects:** every site. The upgrade needs planned downtime, and it
cannot be undone by putting the old version back.

**What changed:**

- Every tile is an item of a tile type, and where it shows is a **placement**: a
  region, a weight, whether it is shown, and its visibility. Both have the id the
  tile had. Pages look the same, and the tile screens, the tile tools,
  `trovato import` and `tile.*.yml` files work as before.
- The table `tile` is gone. A plugin or a script with SQL of its own on `tile`
  fails until it is changed. The published `ritrovo_importer` is one: it writes
  the text of its five tiles there.
- An empty list of paths or roles hid a tile everywhere, and hides it still: the
  tile is there and not shown. If you turn it on, it has no such rule any more
  and shows everywhere, so set the rule first.
- `paths_exclude` beside `paths` was never read and is dropped, so nothing
  changes on a page.
- A tile that was on a stage other than Live was on no page. It is a Live tile
  now, not shown.
- A site may have 500 tiles. One with more keeps them all, and can add none.

**Before you upgrade,** look for tiles that stop it: a visibility that is not an
object, a rule of the wrong kind, more than 100 paths, a path over 255 bytes once
its special characters (`\ * ? { } [ ]`) are escaped, or the id of an item.

```sql
SELECT t.id, t.machine_name, b.machine_name AS site, t.visibility
FROM tile t JOIN tenant b ON b.id = t.tenant_id
WHERE jsonb_typeof(t.visibility) IS DISTINCT FROM 'object'
   OR EXISTS (SELECT 1 FROM item i WHERE i.id = t.id)
   OR (t.visibility ? 'audience' AND jsonb_typeof(t.visibility->'audience') <> 'string')
   OR EXISTS (SELECT 1 FROM unnest(ARRAY['paths', 'paths_exclude', 'roles', 'item_types']) k
              WHERE t.visibility ? k AND
                    (jsonb_typeof(t.visibility->k) <> 'array'
                     OR jsonb_path_exists(t.visibility->k, 'strict $[*] ? (@.type() != "string")')))
   OR jsonb_path_exists(t.visibility, 'lax $.paths[100]')
   OR jsonb_path_exists(t.visibility, 'lax $.paths_exclude[100]')
   OR EXISTS (SELECT 1 FROM unnest(ARRAY['paths', 'paths_exclude']) k,
                             jsonb_path_query(t.visibility, ('lax $.' || k || '[*]')::jsonpath) p
              WHERE octet_length(regexp_replace(p #>> '{}', '([\\*?{}[\]])', '\\\1', 'g')) > 255);
```

The release you run may have the table `tile_placement` already (0.106 and
later). If it does, ask this too: a placement may have the id or the name of a
tile.

```sql
SELECT t.id, t.machine_name, b.machine_name AS site, p.id AS placement
FROM tile t JOIN tenant b ON b.id = t.tenant_id
JOIN tile_placement p ON p.id = t.id
  OR (p.tenant_id = t.tenant_id AND p.machine_name = t.machine_name
      AND t.stage_id = '0193a5a0-0000-7000-8000-000000000001');
```

A row here may stop the upgrade, with "tile(s) cannot become items" and each
tile's name, id, site and reason. Nothing is changed then, and the version you
run keeps running. Change the tile or delete it, and start the upgrade again. The
queries count every path as it is written, so a tile with a path twice, or one
with encoded characters, may still fit.

**What to do:** stop every server of the site, back up the database, and start
the new version, which migrates before it serves. A database with
10,000 tiles took about 7 seconds on a busy workstation. Tiles move
10,000 at a time, and an upgrade that is interrupted goes on where it stopped
when you start it again.

**What the upgrade may say.** Each is a warning in the log that starts with "the
tile", its name, its id and its site. None of them changes a page, but where the
table says so.

| The tile, or its rule or setting | What to do |
|---|---|
| "its list of paths let it on no page" (or "of roles") | Nothing, or delete the tile. It is kept and not shown |
| "its paths_exclude was never read beside its paths" | Nothing. To have it, take out `paths`, or wait for the placement screen, which reads both |
| "its paths rule … matched no page, since an address has such a character encoded" | Write the path percent encoded (`/caf%C3%A9`) if the tile should show there |
| "its paths rule … has a character encoded that an address may hold as it is, and now matches both" | Look at the rule: `/a%2Fb` is now `/a/b` too, so a tile may show on one page more |
| "its audience … was no rule", "its visibility has an unknown rule" | Nothing. It let everybody see the tile |
| "its setting … is unknown and is dropped" | Nothing. No template of the kernel read it. A template of your own that did reads a field of the tile's type now |
| "its setting … could not be read and is dropped, which draws it as it was drawn" | Choose the setting again on the tile's form if you want another |
| "its setting … could not be read, so no page showed it" | Correct the setting on the tile's form and turn the tile on, or delete it |
| "nothing draws a tile of the type …" | Nothing, or delete it. Its text is kept and not shown |
| "it was on the stage …" | Turn it on if you want it on the site, or delete it |
| "another tile of its site has its name: it is … now, and so are its HTML id, its CSS class and its own template" | Change your CSS or rename your template (`elements/tile--…`) if it was about this tile |

A config import says the same of a `tile.*.yml` file from before the upgrade.

## Translations are items: planned downtime

**Who this affects:** every site. A site with translations needs planned downtime,
and going back to the old version afterwards needs the backup. A site without
translations needs the stop too, and it is over at once.

**What changed:**

- The words of an item in another language are an item of the type `translation`,
  with versions. Saving a translation keeps the words that were there before.
  **Remove** takes it off the site and keeps its words: open the language on the
  item's **Translate** screen and save it, and it is back.
- A value that means the same in every language (a number, a date, a photo, a
  reference, the address of a link) is the item's own in every language. Change it
  once, and it changes everywhere. A field's form has a new choice, **In other
  languages**, for a photo with words in it, or an address for each language.
- **No page changes on the day you upgrade, but for three mends.** Where a translation
  shows another photo or price than its item today, the upgrade sets that choice for
  the field, so it still does, and names the field in its output. The mends:
  - A picture or file that a translation uses, in a field or in its text, is served to
    everyone who may view the item that is translated, as one that the item uses
    itself is. Visitors were refused it when nothing else they may view used it, and
    saw a broken picture or a link that did not work on the translated page. The
    translated item decides, not the translation: an unpublished one, or one in a
    private group or on a stage, opens nothing. **This opens a file that was hidden on
    purpose too**, when a translation links to one that only an unpublished item, a
    private group or a stage uses: nobody was asked when that link was saved. A query
    under "Before you upgrade" lists every such file.
  - Beside a translation whose stored fields are JSON `null`, a listing now shows the
    item's own picture and summary, as the item's page did.
  - A listing that has a column for the title of a link shows none where the
    translation's link has no title, as the item's page does. It showed the title in
    the item's language.
- Deleting an item deletes its translations, and undoing the deletion brings them
  back with every version. They used to stay behind in the database.
- Erasing the account of a translator keeps the translations of other people's items.
- `trovato domain rewrite-links` rewrites links inside translations too.
- `item_translation` is a view, for your own gathers and for a plugin that reads it.
  It has the columns it had and shows the published translations on Live. Nothing
  can be written through it: a plugin uses `save-translation` and
  `delete-translation`. In its `fields`, a link whose address is the item's is its title alone, under
  `_words`, and a value that is the item's own is left out.

### Before you upgrade

Ask, on the release you run now, which translations cannot be items. The first one
found stops the upgrade with "cannot become an item". Nothing is moved then, but
the migrations before it have run, and the new release does not start until this is
repaired.

```sql
SELECT 'translation' AS what, t.item_id::text AS item, t.language, left(t.title, 60) AS title, (to_jsonb(i) ->> 'kind')::int AS kind,
       length(t.title) AS title_length, i.language AS item_language, NULL AS publish
FROM item_translation t JOIN item i ON i.id = t.item_id
WHERE (to_jsonb(i) ->> 'kind')::int IN (1, 3) OR length(t.title) > 255 OR t.language = i.language
   OR t.language NOT IN (SELECT id FROM language)
UNION ALL
SELECT 'retired stage copy', c.original_id::text, c.language, left(c.title, 60), (to_jsonb(i) ->> 'kind')::int, length(c.title), i.language, NULL
FROM stage_retired_copy_translation c JOIN item i ON i.id = c.original_id
WHERE (to_jsonb(i) ->> 'kind')::int IN (1, 3) OR length(c.title) > 255 OR c.language = i.language
   OR c.language NOT IN (SELECT id FROM language)
UNION ALL
SELECT 'undo record', d.kept -> 'row' ->> 'id', t.word ->> 'language', left(t.word ->> 'title', 60),
       (d.kept -> 'row' ->> 'kind')::int, length(t.word ->> 'title'), d.kept -> 'row' ->> 'language', p.id::text
FROM stage_publish p
CROSS JOIN LATERAL jsonb_array_elements(COALESCE(to_jsonb(p) -> 'undo', '[]')) e(entry)
CROSS JOIN LATERAL (SELECT e.entry -> 'before') d(kept)
CROSS JOIN LATERAL jsonb_array_elements(CASE jsonb_typeof(d.kept -> 'translations')
    WHEN 'array' THEN d.kept -> 'translations' ELSE '[]' END) t(word)
WHERE (to_jsonb(p) ->> 'undone_by') IS NULL AND d.kept ->> 'entity' = 'item'
  AND ((d.kept -> 'row' ->> 'kind')::int IN (1, 3) OR length(t.word ->> 'title') > 255
       OR t.word ->> 'language' = d.kept -> 'row' ->> 'language'
       OR t.word ->> 'language' NOT IN (SELECT id FROM language));
```

It runs on 0.107 and on a database that is past it; `kind` is empty on 0.107, whose
items have none. A site that never had the translation plugin has no table
`item_translation`; leave out the first part there. No row, nothing to do.
Otherwise, by what the row says:

| The row | Do this |
|---|---|
| `language` is not a language of the site | Add it under **Languages**. It has to stay: a language that has translations is not deleted, and one taken off the site counts, because its words are kept and nothing deletes them for good yet. If you want neither the words nor the language, delete these rows of `item_translation` before you upgrade |
| `title_length` is over 255 | The script below cuts it. Or give it a shorter title on the **Translate** screen first |
| `kind` is 1 (a comment) or 3 (a form submission) | Nobody could have written it on a screen. The script below takes it out of the way |
| `language` is `item_language` | The item is written in that language, so its own words are the ones to keep. But where the site's default language is another one, a page in the item's language shows this row in place of the item's words: open the page, and copy what you want to keep into the item first. Then the script below takes the row out of the way |
| `what` is `undo record` | Add the language, if that is what is missing. Otherwise save the words with the query below, and then remove the record: `trovato stage prune-publishes --older-than <days>` deletes every record that is older. Those publishes can no longer be undone |

The script is
[`scripts/upgrade/repair-translations.sql`](scripts/upgrade/repair-translations.sql)
of the new release:
`psql "$DATABASE_URL" -v ON_ERROR_STOP=1 -f repair-translations.sql`. It first
copies each row it touches, with every column, to a table of its own,
`translation_set_aside`, which nothing reads. The copies stay there, after the upgrade
too, until you drop that table. After it, or at once when the upgrade had already stopped, start the
upgrade again.

The words in the undo records, all of them, with the publish each belongs to (0.107
keeps none, and does not know the columns):

```sql
SELECT p.id AS publish, p.stage_label AS stage, e.entry -> 'before' ->> 'title' AS item,
       t.word ->> 'language' AS language, t.word ->> 'title' AS title, t.word -> 'fields' AS fields
FROM stage_publish p
CROSS JOIN LATERAL jsonb_array_elements(p.undo) e(entry)
CROSS JOIN LATERAL jsonb_array_elements(CASE jsonb_typeof(e.entry -> 'before' -> 'translations')
    WHEN 'array' THEN e.entry -> 'before' -> 'translations' ELSE '[]' END) t(word)
WHERE p.undone_by IS NULL AND e.entry -> 'before' ->> 'entity' = 'item'
ORDER BY p.started, 3, 4;
```

**Ask which files the upgrade opens to visitors.** This lists each file that a
translation names, in a field or in its text, that its item does not use itself, and
that no published item outside a group uses. It is written for 0.107. On a database that
is past 0.107, put the rest of the first `-- 0.108` line in place of the line above it,
and take the comment off the second:

```sql
WITH uses (file, item) AS (
  SELECT file_id, item_id FROM file_reference
  -- 0.108 has no such table: SELECT f.id, r.source_id FROM item_reference r JOIN file_managed f ON f.media_id = r.target_id
), named (item, language, field, key) AS (
  SELECT t.item_id, t.language, e.key, k.key
  FROM item_translation t
  CROSS JOIN LATERAL jsonb_each(CASE jsonb_typeof(t.fields) WHEN 'object' THEN t.fields ELSE '{}' END) e
  CROSS JOIN LATERAL jsonb_path_query(e.value, 'strict $.** ? (@.type() == "string")') s(value)
  CROSS JOIN LATERAL (
    SELECT replace(regexp_replace(lower(s.value #>> '{}'), '^\s*(urn:uuid:)?\{?|\}?\s*$', '', 'g'), '-', '')
    UNION ALL
    SELECT 'local://' || m[1]
    FROM regexp_matches(s.value #>> '{}', '(?:local://|/files/)([A-Za-z0-9/_.~-]*)', 'g') m
  ) k(key)
)
SELECT DISTINCT i.id AS item, i.title, n.language, n.field, f.filename AS file,
       (SELECT name FROM users WHERE id = f.owner_id) AS uploaded_by,
       (SELECT string_agg(DISTINCT o.title, ', ') FROM uses u JOIN item o ON o.id = u.item
        WHERE u.file = f.id) AS used_by
FROM named n
JOIN (SELECT id, replace(id::text, '-', '') AS key FROM file_managed
      UNION ALL SELECT id, uri FROM file_managed
      -- 0.108 has these too: UNION ALL SELECT id, replace(media_id::text, '-', '') FROM file_managed UNION ALL SELECT id, 'local://' || substr(public_path, 8) FROM file_managed
     ) k ON k.key = n.key
JOIN file_managed f ON f.id = k.id AND f.status = 1
JOIN item i ON i.id = n.item AND i.tenant_id = f.tenant_id
WHERE NOT EXISTS (SELECT 1 FROM uses u WHERE u.file = f.id AND u.item = i.id)
  AND NOT EXISTS (SELECT 1 FROM uses u JOIN item o ON o.id = u.item
                  WHERE u.file = f.id AND o.status = 1
                    AND o.stage_id = '0193a5a0-0000-7000-8000-000000000001'
                    AND NOT EXISTS (SELECT 1 FROM group_relationship g
                                    WHERE g.target_type = 'item' AND g.target_id = o.id))
ORDER BY 2, 3, 4;
```

`used_by` names the items that use the file today, none of which a visitor may view. A
row with nothing there is most often a picture that was meant for the translation. Where
readers of the translated item should not have the file, take the link or the value out
of the translation on its **Translate** screen before you upgrade.

Then ask what of your own hangs on the table: a view, a foreign key, a function that
takes its rows. The upgrade replaces the table by a view, and stops at once with "cannot
become a view while these use it" rather than remove what is yours.

```sql
SELECT DISTINCT pg_describe_object(d.classid, d.objid, d.objsubid) AS object
FROM pg_depend d
JOIN pg_class c ON c.oid = to_regclass('item_translation')
JOIN pg_type t ON t.oid = c.reltype
WHERE d.deptype = 'n'
  AND ((d.refclassid = 'pg_class'::regclass AND d.refobjid = c.oid)
       OR (d.refclassid = 'pg_type'::regclass AND d.refobjid IN (t.oid, t.typarray))
       OR (d.refclassid = 'pg_constraint'::regclass
           AND d.refobjid IN (SELECT k.oid FROM pg_constraint k WHERE k.conrelid = c.oid)));
```

A stock site has none. Keep the definition of each one it prints, drop it, and make it
again after the upgrade: `item_translation` is there under its name and with its columns.
A foreign key cannot be made again, because it would point at a view. Point it at the
item (`item_id`) instead. Three things of your own go with the table and do not stop the
upgrade, so note them: a `GRANT` on it and its membership of a publication have to be
made again (a publication takes no view: publish `item`), and an index of your own on it
is gone, because a view has none.

**The words of items that were deleted** went on lying in the table. They are not
moved, and this is the last time you can read them. Save what this prints if you
want any of it:

```sql
SELECT t.* FROM item_translation t
WHERE NOT EXISTS (SELECT 1 FROM item i WHERE i.id = t.item_id);
```

### The upgrade

Stop every server of the site, back up the database, and start the new version,
which migrates before it serves. Translations move 10,000 at a time, and an
upgrade that is interrupted goes on where it stopped when you start it again.
120,000 translations, 16 MB of words, took a little over a minute on a laptop. While
they move they are there twice: have free disk of about twice what this prints, of
which half is given back at the end.

```sql
SELECT pg_size_pretty(pg_total_relation_size('item_translation'));
```

### Afterwards

- **Export the item types your config files hold**, when the output named a field
  that is now translatable, or this prints one. An import of the old file is
  refused while a translation holds a value of its own there.

```sql
SELECT t.type, NULL AS site, f ->> 'field_name' AS field
FROM item_type t CROSS JOIN jsonb_array_elements(t.settings -> 'fields') f
WHERE f -> 'settings' -> 'translatable' = 'true'
UNION ALL
SELECT t.type, t.tenant_id::text, f ->> 'field_name'
FROM site_item_type t CROSS JOIN jsonb_array_elements(t.settings -> 'fields') f
WHERE f -> 'settings' -> 'translatable' = 'true';
```

  `site` is empty for the types every site shares, and the site's id for a type a
  hosted site made or changed for itself.

  Where such a value is only an old copy, choose **The same in every language** on
  the field's form. It lists the translations, and asks.
- **Undoing a publish from before the upgrade** that changed or deleted a translated
  item reports a conflict, because its record does not say what the translations were.
  Look at the item, and choose **Overwrite**.
- **For plugin authors:** drop `item_translation` from `db_tables` where you only wrote
  to it. Reading it still needs the line. Drop it from `site_tables` in any case: a
  manifest that has it there no longer loads, because a view is no plugin's table. A query over `item` that names no kind now
  finds translations too: say `kind = 0`, which is content.

## A role can require a second factor

Nothing to do. The setting is off until an administrator ticks "Requires a second
factor" on a role; tick it only when every server is upgraded, since the previous
version does not know it. [docs/admin-permissions.md](docs/admin-permissions.md#requiring-a-second-factor)
has the rules, and [docs/api-reference.md](docs/api-reference.md) what a script that
signs in at `POST /user/login/json` as such an account gets.

**Before you tick it** for administrators, check that `ENCRYPTION_KEY` is set, set up your
own second factor, and keep a shell on the server at hand. The role form warns when the
key is missing.

## Signing in asks for the second factor

**Who this affects:** every account that turned on two-factor authentication at
`/user/two-factor`, and every script that signs such an account in. An account
without it signs in as before, on a server with or without `ENCRYPTION_KEY`.

**What changed:**

- After the password, `/user/login/verify` asks such an account for the code its
  app shows, or for one of the recovery codes it was given at setup. External sign
  in and account recovery ask too. A passkey sign in does not.
- `POST /user/login/json` answers `401` with the code `second_factor_required`.
  Send the password again with the code from the app in the field `code`. API
  tokens and OAuth clients are not affected.
- The kernel checks a code with a key it opens with `ENCRYPTION_KEY`. **Without
  that key, or with another one, an account with two-factor authentication cannot
  sign in**, except with a passkey. The page says to contact the administrator, and
  the log names the account and `ENCRYPTION_KEY`.
- People signed in now stay signed in.
- A theme that replaces the sign in page needs no change. The new page is
  `templates/user/login-verify.html`.

**Before you upgrade,** list the accounts this is about:

```sql
SELECT u.name, u.mail, u.tenant_id
FROM user_totp t JOIN users u ON u.id = t.user_id
WHERE t.confirmed_at IS NOT NULL;
```

When there are any, check that `ENCRYPTION_KEY` is set for every kernel process,
the same on all of them, and is the one that was set when those accounts turned it
on. Each of them can see it at `/user/two-factor`: "This site cannot check codes at
the moment" means that the key is missing or is not the one. Put the right key back
first. If one of them is your only administrator, keep a shell on the server at hand.

**To get an account back in** when its phone and recovery codes are lost, or the key
is: an administrator opens the account at `/admin/people` and presses **Reset second
factor**, or, when no administrator can sign in, on the server:

```sh
trovato user reset-second-factor <username>
```

Add `--site <name>` for an account of a hosted site. It needs no `ENCRYPTION_KEY`.
The password alone signs in afterwards, until the person sets it up again.

## Tags as items: a type named `tag` stops the upgrade

**Who this affects:** an install, or a hosted site, that made an item type of its
own named `tag`. Nobody else: the upgrade needs no downtime, and the previous
version can be put back.

**What changed:** the kernel seeds an item type `tag` of the new kind `tag`, the
type its category tags will be stored as. The migration that seeds it stops with
a message naming the type, or the site that owns one, rather than read the items
of a content type as tags.

**Before you upgrade:** look for such a type, and rename it if there is one.

```sql
SELECT 'network' AS owner, type, kind FROM item_type WHERE type = 'tag'
UNION ALL
SELECT t.machine_name, s.type, 'content' FROM site_item_type s
JOIN tenant t ON t.id = s.tenant_id WHERE s.type = 'tag';
```

No row, or one row of kind `tag`, needs nothing.

## A permission belongs to the plugin that first declared it

**Who this affects:** a site that runs plugins of its own. A site with only the
shipped plugins loses no permission and no grant.

**What changed:**

- A role holds a permission by its name. That name now belongs to the plugin that
  first declared it, as `plugin_permission` has it at the upgrade. Another plugin
  that declares it is refused that one permission and keeps its others. It used to
  take the permission over at the next start, with every grant.
- The permissions of the plugins that ship with Trovato are theirs, enabled or
  not. A plugin of your own that has one today keeps it until the shipped plugin
  declares it. A new one is refused. The kernel's permissions, and the ones it
  makes for another's content type, are never given to a plugin that does not have
  them already.
- `trovato plugin uninstall <name>`, and Uninstall at `/admin/plugins`, now take the
  plugin's permissions from every role, hosted sites' roles included. Enabling the
  plugin again gives back only what the plugin's own migrations grant
  (`trovato_contact` opens the contact form to visitors again, for one): grant the
  others again. Disabling still takes nothing. After an uninstall, `config import`
  refuses a role file that still names one of the permissions, as it does for any
  permission nothing on the site declares.
- An uninstall needs the plugin's files when it ever ran migrations. If you deleted
  or renamed the directory of a plugin of your own, put the old one back,
  uninstall it, and then remove it: until then its permissions stay its own.
- A log line from a plugin carries the plugin's real name, whatever name the
  plugin sent. A message is cut at 8 KB and line breaks in it are written as `\n`.
  Every event in the server's log is now one line, a long error included. A log
  filter or alert that matches a name a plugin made up, or the unquoted `key`,
  `resolved_key`, `queue`, `owner`, `timer`, `role`, `owner_type`, `denied`,
  `permission`, `reason` (of a lifecycle tap) or `error` (of a failed tap) field of
  a kernel message about a plugin, needs a change: those fields are now in quotes.

**Before you upgrade,** list the permissions two plugins may both declare. Search
your own plugins' `tap_perm` for a name the site already has:

```sql
SELECT name, plugin FROM plugin_permission ORDER BY name;
```

**After you upgrade,** `/admin/plugins` lists each refused permission under
"Declarations dropped at startup", with its owner and what to do, and the log has
`a plugin was refused a permission that is not its own`. Give the refused plugin's
permission another name and grant that, or uninstall the owner when it is no longer
used.

## A plugin whose name is not its own does not load

**Who this affects:** a site that runs plugins of its own, or a changed copy of a
plugin that ships with Trovato. A site with only the shipped plugins changes
nothing.

**What changed:** a plugin's name is checked where it is found, and a plugin is
refused when

- its name is not 2 to 40 lowercase letters, digits and underscores starting with
  a letter, or its directory, its manifest file and the `name` in the manifest are
  not one name;
- its name is one the kernel uses for itself (`kernel`, `core`, `system`, `admin`,
  `trovato`, `translate`, `api`, `cron`, `file`, `files`, `health`, `install`,
  `oauth`, `search`, `static`, `user`, `config`, `content`, `network`, `people`,
  `reports`, `structure`, `v1`, or anything starting with `_` or
  `kernel_`);
- its name starts with `trovato_` or `test_`, or is `ritrovo_importer`, and it is
  not in the **first** directory of `PLUGINS_DIR`;
- another directory of `PLUGINS_DIR` has a plugin of the same name. Then **both**
  are refused, also when one of them shipped with Trovato. The later one used to
  win. A directory holds the name its manifest says, so a backup copy beside a
  plugin (`notes.bak` with `name = "notes"`) counts: move it out of `PLUGINS_DIR`.

Two more things follow a name. An admin page or API path named for a shipped
plugin (`/admin/config/locale`) is not served by a plugin of its short name
(`locale`) while the shipped one runs, and a tool belongs to the plugin with the
longest name it starts with. The log names each one that is left out.

A refused plugin does not run: its own pages and taps are gone. (What the kernel
itself serves for an enabled plugin, such as comments, stays.) The server starts, the
other plugins run, and the plugin stays installed and enabled with its data, so it
works again once the cause is gone. `/admin/plugins`, `trovato plugin list` and the
log say why each one was refused. When the refused plugin fills a provider slot
(`SLOT_...`), that slot does not work until then.

**Find out before you upgrade.** The new release can check your plugins without a
database and without changing anything. Give it your own `PLUGINS_DIR`:

```sh
PLUGINS_DIR=/path/to/plugins:/path/to/site-plugins trovato plugin check
```

With the container image, mount your plugins where your install does:

```sh
docker run --rm -v /path/to/site-plugins:/plugins-extra:ro \
  -e PLUGINS_DIR=/app/plugins:/plugins-extra \
  ghcr.io/jeremyandrews/trovato:<new version> ./trovato plugin check
```

It prints each plugin that would not load with its directory and what to do, and
fails when there is one.

**What to do:**

- **You replace a shipped plugin on purpose,** or run one with a `trovato_`,
  `test_` or `ritrovo_importer` name from your own directory: list the names in
  the new setting, comma separated. The later directory then wins, as before.
  Give the command above the setting too, to see that it is enough. The release
  you run now ignores it, so you can set it before the upgrade.

  ```sh
  PLUGIN_OVERRIDES=trovato_blog,ritrovo_importer
  ```

- **`PLUGINS_DIR` lists your directory first:** put the directory of the shipped
  plugins first. The first one counts as the shipped one.
- **Only the directory or the file has another name:** rename it to the `name` in
  the manifest. Nothing stored changes.
- **The name itself is refused:** the plugin needs another one, and what it stored
  is kept under the old one. Its status, migrations, settings, permissions and
  waiting queue jobs do not move by themselves, so rename it on a copy of the
  site first. To remove such a plugin with its tables instead, uninstall it
  **before** the upgrade: the new release does not uninstall a plugin by a name
  the kernel uses.

## Translations get an item type named `translation`, and a comment must have an item

**Who this affects:** a site that has an item type with the machine name
`translation`. And every site a little: the indexes of `item` that serve listings
are built again, without translations; writes go on while they are.

**Check before you upgrade, on the release you run now.** The upgrade stops at a
type of that name, and stopping there is downtime: the migrations before it are
already in the database, some of which the old release cannot run on, and the new
release does not start until the rest have run. No content is lost, but the site
is down until you have renamed the type.

```sql
SELECT 'network' AS owner, i.type, i.label FROM item_type i
WHERE i.type = 'translation' AND COALESCE(to_jsonb(i) ->> 'kind', 'content') = 'content'
UNION ALL
SELECT t.machine_name, s.type, s.label FROM site_item_type s
JOIN tenant t ON t.id = s.tenant_id
WHERE s.type = 'translation' AND COALESCE(to_jsonb(s) ->> 'kind', 'content') = 'content'
UNION ALL
SELECT COALESCE(t.machine_name, 'network'), g.machine_name, 'group type: ' || g.label
FROM group_type g LEFT JOIN tenant t ON t.id = g.tenant_id
WHERE g.machine_name = 'translation'
   OR g.config -> 'content_types' @> '[{"item_type": "translation"}]'
UNION ALL
SELECT DISTINCT t.machine_name, i.type, 'groups with no group type'
FROM item i JOIN tenant t ON t.id = i.tenant_id
WHERE EXISTS (SELECT 1 FROM group_relationship r WHERE r.group_id = i.id)
  AND NOT EXISTS (SELECT 1 FROM group_type g WHERE g.machine_name = i.type
                  AND (g.tenant_id IS NULL OR g.tenant_id = i.tenant_id))
UNION ALL
SELECT DISTINCT t.machine_name, i.type, 'items not listed by the group type: ' || g.machine_name
FROM group_relationship r JOIN item i ON i.id = r.target_id JOIN tenant t ON t.id = i.tenant_id
JOIN item o ON o.id = r.group_id
JOIN group_type g ON g.machine_name = o.type AND (g.tenant_id IS NULL OR g.tenant_id = o.tenant_id)
WHERE r.kind = 'content' AND NOT COALESCE(g.config -> 'content_types', '[]')
      @> jsonb_build_array(jsonb_build_object('item_type', i.type));
```

When this prints nothing, you have nothing to do. Otherwise rename the type, as
below, before you upgrade. A group type and the item type of its groups have one
name, and one run of the script renames both. A group type with another name is
printed when its groups hold items of the type, and the same run changes its list.

**If you renamed such a type with a copy of the script from before it knew of group
types**, and the query prints a group type and no item type, the groups of that name,
or the renamed items in groups that list the old one, follow no group's rules now, so
what is private is open to everybody with `access content`. Run the script of this
release with the same names, also after the upgrade: it puts the group types right and
leaves the rest alone. When sites gave their types different names, first read
[Types renamed to several names](#types-renamed-to-several-names).

**What changed:** the kernel adds the item kind and the item type `translation`,
where the words of an item in another language will be kept. No translation has
moved yet. The database now holds that a comment is on an item, and that no other
item is. A form submission is no longer translated, for an administrator either:
like a comment, it is what one person said. A config import refuses a file that
would turn one of the kernel's own types (`comment`, `menu_link`, `translation`)
into a type of another kind.

### Renaming the type

No screen or command of Trovato renames an item type, so it is done in the
database, by a script that comes with the new release. It works on 0.107.0, before
the upgrade, and on a database the upgrade has stopped at. Items, their versions,
their translations and their addresses are kept.

1. Back up the database. Where the site has many items of the type, choose a quiet
   hour: each of them is written once, and searched anew.
2. Take [`scripts/upgrade/rename-translation-type.sql`](scripts/upgrade/rename-translation-type.sql)
   from the new release, put the new name and the site in its `SET LOCAL`
   lines, and run it, once for each line the query above printed:
   `psql "$DATABASE_URL" -v ON_ERROR_STOP=1 -f rename-translation-type.sql`. It is
   one transaction, and also renames what else holds the type's name: its unique
   values, search weights, lenses, permissions, the fields that refer to it,
   gathers, tiles, the group type of the name, the group types that hold it,
   address patterns and document ingest mappings. Two sites may give their types one
   new name: search weights, lenses and ingest mappings are kept once for all sites,
   and stay as the first run wrote them. Where a group type of the network governs
   groups of the old name on another site too, or would govern those of a type with
   the new name there, or was for types that have several new names already, or the new
   name is taken by a group type, it stops, says so and changes nothing.
3. Run `trovato cache clear`, when the site is running.
4. Ask what still names the type, and correct it by hand: a listing that filters on
   it, a block on a page, a change waiting in a stage. A line may also be the same
   word used for something else.

```sql
SELECT 'gather ' || query_id AS what FROM gather_query
    WHERE definition::text || display::text LIKE '%"translation"%'
UNION ALL SELECT 'tile ' || machine_name FROM tile
    WHERE config::text || visibility::text LIKE '%"translation"%'
UNION ALL SELECT 'group type ' || machine_name FROM group_type
    WHERE machine_name = 'translation' OR config::text LIKE '%"translation"%'
UNION ALL SELECT 'setting ' || key FROM site_config WHERE value::text LIKE '%"translation"%'
UNION ALL SELECT 'item type ' || type FROM item_type WHERE settings::text LIKE '%"translation"%'
UNION ALL SELECT 'item type ' || type FROM site_item_type WHERE settings::text LIKE '%"translation"%'
UNION ALL SELECT 'staged change to ' || a.entity_type || ' ' || a.entity_id
    FROM config_stage_association a JOIN config_revision r ON r.id = a.target_revision_id
    WHERE a.entity_id = 'translation' OR r.data::text LIKE '%"translation"%'
UNION ALL SELECT 'item ' || id || ' (' || title || ')' FROM item
    WHERE fields::text LIKE '%"translation"%';
```

5. What is outside the database is yours to change:
   - **Exported config.** Export again after the rename, and delete the old
     `item_type.translation.yml`. Files that name the type (items, gathers, tiles,
     roles, lenses, search) are written with the new name.
   - **A plugin that declares the type** makes it again when it starts. Install a
     version that declares the new name before you upgrade. The same goes for a
     plugin's own tables and settings that hold a type name; of those shipped with
     Trovato only the document ingest mapping does, and it is carried above.
   - **Templates** named after the type, such as `elements/item--translation.html`.
   - **Links and programs** that name it: `/item/add/translation`, and
     `/api/v1/items?type=translation`.

If the upgrade has already stopped: do steps 1 and 2, run `trovato migrate` again,
start the new release, then do the others.

### A comment without an item

A site on 0.107.0 or older has nothing to check: its comments are in a table of
their own, which holds this already. On a build where comments are items
already, or where the upgrade stopped at an item, this lists what a statement
written by hand left behind:

```sql
SELECT id, kind, title, host_id FROM item
WHERE (kind = 1) <> (host_id IS NOT NULL);
```

Delete such a comment, or set `host_id` to the item it is on; set `host_id` of an
item of another kind to NULL. Then run `trovato migrate` again.

### Disk space, and plugins that query `item`

The new indexes need about as much free disk space as the largest of the ones
they replace, `idx_item_fields`, because each old one is dropped when its
replacement is ready.

**For plugin authors:** a raw query over `item` that does not say which kind it
wants still answers the same, but no longer uses the indexes that serve listings
(by date, title, fields, search text or author), because those leave translations
out. Say `kind = 0`, which is content, as in `WHERE type = 'blog' AND kind = 0`.

### Types renamed to several names

An older copy of the script may have given the types of two sites two names, while one
group type of the network was for both. **Before you run the script again, check every
site where it was run**: write down the new name each site chose, and look for each in
what the query above prints. A site whose groups are empty is not printed, and the
script does not wait for it. So give its type a group type **first**: for the first
case below put its new name on the list yourself, for the second make the copy. The
script has nothing left to do for that site.

- **A group type that only lists the old name** gets each new name beside the others:
  run the script once for each site, with that site's new name. The old name stays on
  the list, and the query goes on printing the group type, until the last is done. If
  an item it waits for never had the old name, take the old name off the list yourself.
- **A group type that has the old name** can take one new name only. The script stops,
  names every type whose groups have no group type, and changes nothing. Give each of
  the other types a copy of the group type under its own name, as below, and then run
  the script for the one that is left.

This makes the copy. Put the type's new name for `OTHER_NAME`, and `translation` for
`profile` where that is the old name:

```sql
INSERT INTO group_type (machine_name, label, config, created, changed, tenant_id)
SELECT 'OTHER_NAME', label, config, created, changed, tenant_id
FROM group_type WHERE machine_name = 'profile';
```

## The development database role is not a superuser

**Who this affects:** you develop or test Trovato on the PostgreSQL of
`docker-compose.yml`. Nothing changes for a production site: its role is yours to
choose, and `deploy/aws` already uses one that is not a superuser. The
question below tells what yours is.

**What changed:** a new volume has three roles. The kernel still connects as
`trovato` (`POSTGRES_USER` and `POSTGRES_PASSWORD` in `.env`), which is no superuser
now and acts as `trovato_owner`, the owner of every database. The server's superuser
is `trovato_superuser`, which can log in only inside the container. So a query that
needs a superuser fails on your machine and in CI, not first on a real site.

**A volume you have keeps working as it is**, and its `trovato` stays a superuser.
This says `t` when you have that kind:

```sh
docker compose exec postgres psql -U trovato -d trovato -c 'SELECT rolsuper FROM pg_roles WHERE rolname = session_user'
```

**The containers of `docker-compose.cluster.yml`** hold nothing to keep: remove
them once with `docker compose -f docker-compose.cluster.yml down -v`.

**To move a volume to the plain role,** stop every kernel and test that uses it,
then:

```sh
docker compose up -d --wait postgres
docker compose exec -T postgres bash < docker/postgres/move-to-plain-role.sh
```

It renames the superuser, makes the two roles, and gives `trovato_owner` every
database the old role owned with all the kernel, its plugins and its tests keep there.
No row changes, and the password and `DATABASE_URL` stay the same. A template database,
one that takes no connections, an event trigger or a foreign data wrapper of your own
stays with the superuser. If it stops half way, run the second command again. It also sets the
limit on temporary files of the entry below. On a volume that has the new roles,
name `trovato_superuser` in commands of your own that need a superuser. On a volume
that is already moved, the script changes nothing.

## A config import refuses the translations the screen refuses

**Who this affects:** a site that keeps translations as config files
(`item_translation.<item id>.<language>.yml`) and imports them with `trovato
config import`. Nothing stored changes and there is no downtime.

**What changed:** an import is refused a translation of a comment or of a form
submission, one into the item's own language, one without a title, and one whose fields are not given by
name. Nothing of the set is written while it holds such a file. A file that says
exactly what the site has stored is never refused, and writes nothing, so a
site's own export still goes back in. The import also fires `tap_item_update` for
each translation it changes, so a plugin that reacts to a changed item now hears
of these. When it cannot load the plugins, it writes no translation and says so.

**Before you upgrade,** list the stored translations whose file another site
would refuse, or this one once the file is changed:

```sql
SELECT t.item_id, t.language, t.title FROM item_translation t
JOIN item i ON i.id = t.item_id
WHERE i.kind IN (1, 3) OR i.language = t.language OR btrim(t.title) = ''
   OR jsonb_typeof(t.fields) NOT IN ('object', 'null');
```

A translation without a title: open the item's **Translate** screen, choose the
language, give it a title and save.

A title does not cure a translation of a comment or of a form submission, or one
into the language the item is written in now, and the screen refuses both. Where the site's default is
another language, a page in the item's language shows such a row in place of the
item's own words, so copy what you want to keep into the item first. Then remove
the stored row. Deleting only the file
does not help, because the next export writes it again. The upgrade that makes
translations items asks for this too, and brings a script that does it and keeps a
copy: ["Translations are items"](#translations-are-items-planned-downtime).

Run `trovato cache clear`, then export again. `trovato config import <dir>
--dry-run` names every file that is still refused, and writes nothing.

## A plugin's calls have limits on rows, bytes, locks and instructions

**Who this affects:** a site that runs a plugin of its own, or one from another
repository, that reads a very long table in one call, holds or waits for locks, or
computes for a long time. The plugins shipped with Trovato are not affected.
There is no downtime and no data changes.

**What changed:**

| Setting | Default | A plugin past it |
|---|---|---|
| `PLUGIN_LIMIT_QUERY_ROWS` | 10,000 rows from one SQL statement | gets -89 (`ERR_DB_RESULT_TOO_LARGE`) and no rows; a write is rolled back |
| `PLUGIN_LIMIT_QUERY_BYTES` | 16 MB from one SQL statement | the same |
| `PLUGIN_LOCK_TIMEOUT_MS` | 2,000 ms waiting for a lock | gets -12 (`ERR_SQL_FAILED`); before, it waited as long as the statement may run, 5 or 30 seconds |
| `PLUGIN_MIGRATION_STATEMENT_TIMEOUT_SECS` | 1,800 s for one statement of its migration | the migration rolls back; before, it had no limit |
| `PLUGIN_ENABLE_FUEL` | on, was off | see the next two |
| `PLUGIN_FUEL_LIMIT` | 10,000,000,000 instructions in one call | the call ends with an error |
| `PLUGIN_BACKGROUND_FUEL_LIMIT` | 150,000,000,000 for cron, queue jobs and timers | the same, and a queue job is not tried again |

`PLUGIN_BACKGROUND_FUEL_LIMIT` follows your other settings when it is not set: it is
1,000,000,000 for each second of `PLUGIN_BACKGROUND_TAP_DEADLINE_SECS`, and never
less than `PLUGIN_FUEL_LIMIT`. A zero for either fuel limit is the default now, not
no fuel.

A semantic search still returns as many candidates as
`GATHER_SEMANTIC_SEARCH_MAX` allows, also above the row limit.

A setting that a plugin's migration changes with `SET` no longer reaches the
plugins after it.

**Find out before you upgrade.** Turn fuel on in the release you run now
(`PLUGIN_ENABLE_FUEL=true`), use the site for a while, and look for
`all fuel consumed` in the log. For rows, look at each `query_raw` and
`db::select` of the plugin that has no `LIMIT`, and count the rows of its table. If
a plugin's upgrade rewrites a table that takes longer than 30 minutes, raise the
migration setting first.

**After the upgrade** the log line `plugin query refused` names the plugin, the
limit and the statement.

**What to do instead:** read a page at a time
([docs/plugin-development.md](docs/plugin-development.md#limits-on-what-a-call-reads-and-waits)).
Until the plugin does, raise the setting.

**Your database server:** the temporary files of one session should have a limit
as well, so that one query cannot fill the disk. Only a superuser can set it. A new
volume of `docker-compose.yml` has it, and one that exists gets it with the commands
of the entry above. On a server of your own, a superuser sets it on the role of your
`DATABASE_URL`, as `docker/postgres/init/10-roles.sql` does. Building an index on
a very large table uses temporary files too: raise the limit for that. On Amazon
RDS nobody is a superuser, so set `temp_file_limit` (in kB, `4194304`) in the
instance's parameter group; `deploy/aws` does.

## A plugin's raw SQL calls only listed functions

**Who this affects:** a site that runs a plugin of its own, or one from another
repository, that holds `raw_sql` and calls a PostgreSQL function that is not on
the list, or one that a migration or an extension created. The plugins shipped
with Trovato and the Ritrovo importer are not affected. There is no downtime and
no data changes.

**What changed:** raw SQL could call any function outside a short forbidden
list, and some of those run SQL text or change the session. Now it calls the
functions in
[docs/plugin-capabilities.md](docs/plugin-capabilities.md#functions-raw-sql-may-call)
and no others. A statement that calls another is refused with -11
(`ERR_DDL_REJECTED`), and the log line `plugin raw SQL rejected` names the plugin,
the function and the statement. Refused as well:

- `pg_sleep`, which was allowed.
- A function in a schema other than `pg_catalog`, `public.lower(x)` included, and
  so every function your own migrations or an extension created. Triggers, column
  defaults and an extension's operators work as before.
- A listed name, when your database has a function of that name in `public` that
  takes other types: write `pg_catalog.lower(x)`.
- `OPERATOR(schema.+)`, casts to `regclass`, `regproc`, `aclitem` and the other
  types that look a name up in the server's catalog, any other name that begins
  `pg_`, `x ISNULL` (write `IS NULL`), and `current_user` and its like as a table
  in `FROM`.
- `(value).name`, except for the columns `key`, `value` and a few more, and
  `alias.name` after a function in `FROM` whose columns are not named. Write
  `FROM unnest($1::text[]) AS t(slug)` and then `t.slug`, and use the alias `t`
  for nothing else in the statement; read a field of a composite column in the
  plugin instead of in SQL.

**Find out before you upgrade.** List the plugins that hold raw SQL, where
`plugins` is each directory in your `PLUGINS_DIR`:

```sh
grep -nE '^[[:space:]]*(capabilities\.)?raw_sql[[:space:]]*=[[:space:]]*true' plugins/*/*.info.toml
```

Leave out the plugins that came with Trovato. For each one that is left, this
lists every name before a parenthesis in its source, most of them Rust. Compare
those in its SQL with the list:

```sh
grep -rhoE '[A-Za-z_][A-Za-z0-9_."]*[[:space:]]*\(' path/to/the/plugin/src | sort -u
```

And this shows the lines that may hold one of the other shapes, Rust again among
them:

```sh
grep -rniE '::[[:space:]]*"?_?reg[a-z]+|\)[[:space:]]*\.[[:space:]]*[a-z_"]+[^a-z_"(]|from[[:space:]]+(current|session|system)_|operator[[:space:]]*\(' path/to/the/plugin/src
```

This lists the functions in your database that are not PostgreSQL's own. Raw SQL
can no longer call one whose name is not on the list:

```sql
SELECT oid::regprocedure FROM pg_proc
 WHERE pronamespace = 'public'::regnamespace AND prorettype <> 'trigger'::regtype
 ORDER BY 1;
```

Last, look at each function in a `FROM`: does the statement name its columns?

**What to do instead:** compute the value in the plugin, or let a trigger or a
column default of your own table call the function. Instead of
`to_regclass('my_table')`, query the table: the call fails when it is not there.
Change and rebuild the plugin
before you upgrade: the listed functions work in the release you run now too.

## Item taps and listings are about content

**Who this affects:** authors and operators of plugins that implement an item
tap, and sites that link to `/item/{id}` of a media item, a comment or a tag.

**For plugin authors:** `tap_item_presave`, `tap_item_insert`,
`tap_item_update`, `tap_item_update_index`, `tap_item_delete` and `tap_item_view`
used to fire for media items too, which are uploads rather than pages. They now
fire for content alone. If your plugin works on media, add one line above the
first table of its `.info.toml`:

```toml
item_tap_kinds = ["media"]
```

It then hears of both, and each payload says `"kind": "media"` or
`"kind": "content"`. Without the line nothing in the payload changes. A name
that is not a registered kind stops the plugin from loading. The plugins
`trovato_ai`, `trovato_doc_ingest` and `trovato_scheduled_publishing` have the
line. `trovato_webhooks` does not: a webhook on "item created" is no longer
called for an upload. `trovato_semantic` no longer sends the text of media items
to the embedding provider. Its upgrade removes what it kept of them, and a job
still waiting for one is dropped without asking the provider. A server of the
old version that runs beside the new one may still send some until it stops.

**What else changed:**

- Search, the sitemap, the static search index, autocomplete, the dashboard and
  the accessibility report show content only.
- `/item/{id}` of a media item is a 404. The address of a comment, a tag or a
  profile redirects to its own page for those who may see it.
- An item that is not content cannot be saved in a stage or moved to one, as
  media already could not.

**Before you upgrade:** list your own plugins that implement an item tap, and
decide for each whether it is about media.

```sh
grep -ln 'tap_item_' plugins/*/*.info.toml
```

## The kernel's tables are closed to plugins

**Who this affects:** a site that runs a plugin of its own, or one from another
repository, that reads or writes a kernel table such as `item`, `url_alias` or
`plugin_queue`. The plugins shipped with Trovato and the Ritrovo importer are
not affected. There is no downtime and no data changes.

**What changed:** a plugin could name most kernel tables in `db_tables`, and raw
SQL could reach every table outside a short protected list. Now every kernel
table is refused, to read as well as to write:

- A plugin whose manifest names a kernel table in `db_tables`, or under
  `[config] tables`, **does not load**. Its pages and taps are gone until it is
  changed. The log names the plugin and the table.
- Raw SQL that names a kernel table, a `pg_` table or `information_schema` is
  refused with -16 (`ERR_TABLE_NOT_DECLARED`), and the log line
  `plugin raw SQL rejected` names the plugin and the statement.
- A few SQL shapes the kernel's parser cannot follow are refused with -11
  (`ERR_DDL_REJECTED`), for the plugin's own tables too: `ONLY` before a table's
  name, the `TABLE name` command, a reserved word as a name or label without
  quotes or `AS`, a comment directly after an operator, a string continued on
  the next line, and a name with Unicode escapes.
- A plugin refused for its tables can still be disabled and uninstalled. Until its manifest is
  corrected, `trovato config export` leaves out its `[config] tables`.

**Find out before you upgrade.** List the plugins that declare tables or hold
raw SQL, where `plugins` is each directory in your `PLUGINS_DIR`:

```sh
grep -nE '^(db_tables|raw_sql|tables) *=' plugins/*/*.info.toml
```

Leave out the plugins that came with Trovato. For each one that is left, compare
its `db_tables`, its `[config] tables` and the SQL in its source with the
kernel's tables. This lists every table and view that no plugin's migration
made, once you remove your plugins' own tables from it:

```sql
SELECT relname FROM pg_class
 WHERE relnamespace = 'public'::regnamespace AND relkind IN ('r', 'p', 'v', 'm')
 ORDER BY relname;
```

**What to use instead:** `query` to list content, `item-api` to load and save
it, `user-api` for accounts, `variables` for settings, `queue` and `timer` for
background work, `group-api` for groups and `vocabulary` for vocabularies. The
table is in [docs/plugin-capabilities.md](docs/plugin-capabilities.md#kernel-tables).
Change and rebuild the plugin before you upgrade: these interfaces are in the
release you run now, so the changed plugin works on both.

## A menu link's parent is checked wherever a link is written

**Who this affects:** sites with a config set, a script or a plugin that writes
`menu_link.parent_id` itself. The menu screens and the item form already refused
most of this.

**What changed:** the database refuses a menu link that would be its own
ancestor, and one whose parent is on a stage that is neither Live nor the
link's own. A config import that would store either fails, names the file and
writes none of its links. A link given a parent, or moved off Live, in a
repeatable read or serializable transaction is refused too, since the check could
not see what others committed: use read committed, PostgreSQL's default.

**How to find out before you upgrade:** this lists the links already stored that
way. Nothing changes them for you, and they can still be edited:

```sql
WITH RECURSIVE above AS (
    SELECT id, parent_id AS at FROM menu_link WHERE parent_id IS NOT NULL
    UNION
    SELECT a.id, m.parent_id FROM above a JOIN menu_link m ON m.id = a.at
    WHERE m.parent_id IS NOT NULL
)
SELECT id, 'is its own ancestor' AS why FROM above WHERE at = id
UNION ALL
SELECT c.id, 'its parent is on another stage' FROM menu_link c
JOIN menu_link p ON p.id = c.parent_id
WHERE p.stage_id NOT IN (c.stage_id, '0193a5a0-0000-7000-8000-000000000001');
```

**What to do:** when it lists nothing, nothing. Otherwise open the link in
`/admin/structure/menus` and choose another parent, or none. Until then a
publish holds back a staged link of such a tree and says why.

## Each hosted site has its own AI settings and key

**Who this affects:** every network with hosted sites. A standalone site and the
network's own host keep their providers, settings and environment variables, and
behave as before. No downtime.

**What changed:** a hosted site no longer uses the network's AI. **Every hosted
site loses AI at this upgrade until its owner adds a provider with a key of
their own**, on the site's own host at `/admin/system/ai-providers`. Nothing of
the network's is copied to a site. Without a provider the chat, the writing
assistant, AI search, semantic search and the plugins that use AI do nothing on
that site; everything else works, and its AI pages say what is missing.

**What to do before you upgrade:**

- Set `ENCRYPTION_KEY` on every kernel process, the same on all of them, and
  back it up. A site's key is only ever stored encrypted, so without it no site
  can have AI. `openssl rand -hex 32` makes one. If it is set already, leave it.
- Tell your sites' owners that they need an account with an AI provider, and
  that they alone pay for it.

**Who may use AI on a site:** its administrators, until its owner ticks `use ai`
for another role on the site's Permissions page. What the network's roles grant
no longer reaches a site: a visitor who could ask the search for an AI answer
yesterday cannot until the owner allows it. `configure ai` and `view ai usage`
are the site's to grant as well. A row that already gave a site's role one of
the three did nothing before, and the migration deletes it.

**Also:**

- `ai_usage_log` records the site. A past call is counted for the site of the
  account that made it. Past calls of visitors and of plugins say no site and
  stay with the network. This release's AI reports on the network host show the
  network's own use.
- While the previous version is still running beside this one, its processes
  serve hosted sites from the network's key as before. Finish the roll out to
  end that.
- A text format named `ai` or `stages` shares its permission's name with one of
  the kernel's. No new format can take such a name, and one that exists is now
  granted by `use text format <name>`, which no role holds until you tick it.
  See whether you have one:

```sql
SELECT format FROM text_format WHERE format IN ('ai', 'stages')
UNION ALL SELECT format FROM site_text_format WHERE format IN ('ai', 'stages');
```

## Every item's words have a version

**Who this affects:** a site that imported items with `trovato config import`
or the admin import screen, and any site with items that something wrote
without a version. There is no downtime and nothing has to be done first.

**What changed:** an import used to overwrite an item without keeping what it
replaced, unless the item's type is moderated. It now writes a version for every
item it creates or changes. The upgrade gives a version, once, to every item
whose title or fields are not those of its current version, or that has no
version. An old upgrade that rewrote field values, and a scheduled publication
that cleared its date, left such items too. The new version holds the words
that are on the page now, and its log line says that they had no version. Older
versions stay. No page, address, date or author of an item changes.

**What you may notice:**

- An item's history has one more entry, dated the day of the upgrade. With a
  draft waiting, it is dated just before the draft, which still waits.
- A stage with a change to such an item reports a conflict when you publish it.
  Live did change after the stage took its copy, and publishing would have
  overwritten it without a word. Compare the two and choose.

**Before you upgrade,** count the items it will reach:

```sql
SELECT count(*) FROM item i
LEFT JOIN item_revision r ON r.id = i.current_revision_id
WHERE r.id IS NULL OR r.title <> i.title OR r.fields IS DISTINCT FROM i.fields;
```

The site is served meanwhile. On a database of 200,000 items, 100,000 of which
needed a version, it took 38 seconds. It works through 10,000 items at a time
and commits each batch, so saving an item can wait a few seconds for its batch.
If it is interrupted, start the upgrade again and it goes on where it stopped.

**After you upgrade,** if a server of the old version ran a config import while
the upgrade was running, or after it, give its items their versions with the
command below. It is safe to run at any time, and does nothing when there is
nothing to do.

```sql
CALL versions_for_item_words(10000);
```

## Site owners administer their site, and creating content is per type

**Who this affects:** every install with a role that holds `create content`, and
every network with hosted sites. No downtime, and the previous version can be
put back.

**What changed:**

- `create content` no longer exists as a role's permission. Who may create an
  item is decided for each content type, by `create {type} content` (for example
  `create page content`), in the forms, the API, the MCP tools and plugins. The
  permission of the same name that a group gives its members is another thing
  and stays.
- The `owner` role of every hosted site carries the every permission setting.
- Deleting a content type takes its permissions from the roles that held them.

**What each role gains and loses when this version migrates:**

| Role | Gains | Loses |
|---|---|---|
| `owner` of a hosted site, whatever its label | everything on that site, now and for whatever is added later; nothing that is the network's | nothing |
| any role of the network that holds `create content`, `system` among them | `create {type} content` for each of the network's content types | `create content` |
| any role of a site that holds `create content`, `author` among them | the same, and for each of that site's own content types | `create content` |
| an `anonymous` role that holds `create content` | nothing: a visitor who is not signed in could never create with it | `create content` |
| every other role | nothing | nothing |

Nobody loses access: a role could create an item of each of those types through
the tools before. The item forms and the API already asked for the type's own
permission, so a role that held `create content` alone can now create on them
too. Look at who that is before you upgrade:

```sql
SELECT r.machine_name, r.tenant_id FROM roles r
JOIN role_permissions p ON p.role_id = r.id WHERE p.permission = 'create content';
```

**What to do afterwards:**

- Take away what a role should not create: untick `create {type} content` for
  that role on the Permissions page.
- A content type added from now on is created by administrators alone, on a
  hosted site its owners, until somebody ticks its permission for another role.
- In a configuration directory, replace `- create content` in every `role.*.yml`
  with one line for each type the role may create. `trovato config import`
  refuses a file that still names it, and says so.
- A plugin of your own that asks for `create content`, in a route it declares or
  with `current-user-has-permission`, must ask for `create {type} content`.
  Until it does, only administrators pass that check.
- A hosted site created by the previous version while the new one is rolling out
  may still have `create content` on its roles and an owner without the setting.
  Run the two statements of the migrations `site_owners_administer_their_site`
  and `create_content_per_type` again if you created one then; they change
  nothing on a site that has what it needs.

## AI provider keys can be stored encrypted

**Who this affects:** nobody who does nothing. Providers that name an
environment variable keep working unchanged.

**To store a key instead:** set `ENCRYPTION_KEY` for every server of the install
(`openssl rand -hex 32`), restart, and enter the key at
`/admin/system/ai-providers`. Every server needs the same value. Back it up apart
from the database: without it, or with another value, each stored key has to be
entered again. A stored key belongs to the server its provider points at, so
changing the base URL to another host asks for the key again.

## Comments are items: planned downtime

**Who this affects:** every site. The upgrade needs planned downtime, and it
cannot be undone by putting the old version back. A site with no comments needs
the stop too, and it is over at once.

**What changed:**

- Every comment is an item of the type `comment`, with the id, the author, the
  dates and the status it had. Its addresses, the API, the moderation screen,
  votes and mail are the same.
- The table `comment` is gone. A view of that name has its columns, for your own
  gathers and for a plugin that reads it. Nothing can be written through it: a
  plugin that did writes comments with `save-item`.
- `item.comment_count` is gone. A gather still shows and sorts by
  `comment_count`. SQL of your own reads the count from `item_aggregate`, name
  `comments`, scope `public`.
- A published reply under a comment that is not published is no longer counted.
  No visitor could see it, so the number beside an item now agrees with its
  thread. Some numbers get smaller.
- `?page=N` on a thread redirects to an address with a cursor, up to page 200. A
  larger N goes to the first page.
- The JSON API answers 422, naming the rule, where it answered 400 for a comment
  with neither a subject nor a body or with too long a subject. The message
  reads "Enter at least one of Subject or Comment."
- Nobody comments on an item that waits in a stage; the API answers 409.
- A new comment, or an edit, that names a file its writer may not view is
  refused, as an item is. A file the comment named before stays.
- A plugin's `tap_form_validate` is asked about comments sent as JSON too.
- `trovato_spam` judges the subject with the body, and saves its verdict as an
  item. It gives the `system` role the permission `administer comments`.

**Before you upgrade:** look for a comment that has the id of an item, which can
happen where both were imported with their ids:

```sql
SELECT c.id FROM comment c JOIN item i ON i.id = c.id;
```

A row here stops the upgrade with "comment(s) have the id of an item", followed
by the ids. Nothing is changed then, and the version you run keeps running. Give
that comment another id, and its replies and votes with it, or delete it, and
start the upgrade again.

**What to do:** stop every server of the site, back up the database, and start
the new version, which migrates before it serves. 100,000 comments took half a
minute on a busy workstation. Comments move 10,000 at a time, and an upgrade
that is interrupted goes on where it stopped when you start it again. Leave free
disk space of about ten times the size of the `comment` table, for the items, their
revisions and their indexes.

## A hosted site's imported files are read from under its prefix

**Who this affects:** a `host` mode install that loads a site's files with
`trovato import --site`. A single site install, and the network's own imports,
need nothing.

**What changed:**

- A site's `file` record is read from `{site id, simple}/{path}` in the file
  store, not from `{path}`: copy a port's files under the site's prefix before
  importing. The file is stored there and still served at `/files/{path}` on
  that site.
- A path with no `file_managed` row is served on `NETWORK_HOST` only, even with
  `SERVE_UNMANAGED_FILES` on; a site's host answers `404` for it.
- Files already stored outside their site's prefix stay where they are and keep
  serving on their own site; a rerun of their records keeps their URI.

**How to tell:** `SELECT tenant_id, count(*) FROM file_managed WHERE tenant_id <>
'0193a5a0-0001-7000-8000-000000000001' AND uri NOT LIKE 'local://' ||
replace(tenant_id::text, '-', '') || '/%' GROUP BY 1` lists the sites with
files outside their prefix.

## The main menu is a bar, and six menus have tiles

**Who this affects:** every site. The one change to a page you will see without
doing anything is on hosted sites with the seeded main menu: the boxed list
titled "Main menu" under the header is now a horizontal bar, folded behind the
Menu button on a phone. An owner who gave that tile a display of their own keeps
it.

**What changed:**

- Every site gets three more tiles: `social_menu`, `legal_menu` and
  `utility_menu`. Each draws nothing until its menu has a link. A site that
  already has links in a menu of one of those names, or a tile that shows it,
  gets no tile for it.
- The menu named `user` is called `account`, on each site that has no `account`
  menu already. Its links, and what a page shows, are the same. A menu a site
  already called `account` stays out of its account links, as before.
- The main, footer and account links an existing site draws in its header and
  foot stay there. They move into tiles when the site's owner chooses another
  theme, or adds a tile that shows one of them its standard way.
- A theme with a `page.html` of its own, from outside this repository, keeps
  every context variable and draws its menus as before.
- The rules of the lightbox and of a map's pins left `static/css/base.css` for
  `lightbox.css` and `map.css`, linked on a page that has one.

**What to do:** nothing is required. A template or a script of your own that
names the menu `user` in SQL reads `account` now; a template still finds it as
`menus_by_name.user`. While servers of the previous release run beside the
migrated database, they show an empty box where a new tile's menu has no link
and leave out the site's own account links; both end when they stop.

## Alternative text is the media item's, and two old places are dropped: planned downtime

**Who this affects:** every site. The upgrade needs planned downtime, and it
cannot be undone by putting the old version back.

**What changed:**

- An image's alternative text is a field of its media item, and is edited on the
  media item's form. The form on the file's page is gone. The media library, the
  file's page and the accessibility report link to the media item instead.
- The column `file_managed.alt_text` is dropped. Before it goes, a media item
  with no alternative text of its own takes its file's. Text a media item has is
  never replaced.
- The table `file_reference` is dropped: which items use a file is said by the
  index of references to its media item. Before it goes, every permanent file
  that still has no media item gets one, with the rows of the items that use it.
  Those are images placed in a text by their address, and files attached while
  `trovato_media` was not enabled.
- Saving an item gives a media item to every file it uses, in its text too, and
  adds the media type the file needs if the site has none. So the person who
  uploaded a file placed in a text can open it whatever uses it, as was already
  so for an attached file.
- A file a public page uses is served after one read of the database, where it
  took two. This takes effect for the files you have when you run the second
  command below.
- The accessibility report lists the images of the media library that nobody has
  described. An image marked decorative, and an upload with no media item yet,
  are no longer listed.
- Deleting a media item that a page uses leaves the page without its file until
  the page is saved again, which gives the file a new media item.

**What to do:**

1. Take a backup of the database.
2. Stop every server, run `trovato migrate` with the new version and start it.
   The old version refuses to become ready once the new one has migrated. The
   change is one transaction: if it fails, nothing has changed.
3. With the site running again, run:

   ```sh
   trovato aggregates rebuild media_public_uses
   ```

   Until it has run, files are served as they were before, at the old cost.

**How to find out whether something of yours reads the old places:** search your
plugins and scripts for `file_reference` and `alt_text`. A plugin that lists
`file_reference` under `db_tables` or in raw SQL has to read `item_reference`
instead. A configuration set may keep `alt_text` in a `file.*.yml`: it gives an
image its first alternative text, and never replaces what its media item says.

## Menus are records, with a permission of their own

**Who this affects:** every site. Pages look the same as before.

**What changed:**

- Each menu in use has a row in the new `menu` table, made by the upgrade. No
  link is changed.
- On a single site and on a network's own site, **Structure > Menus**, the menu
  tools and the item form's menu settings take `administer menus`, no longer
  `administer site`. The upgrade gives it to every role there that holds
  `administer site`. A hosted site keeps `administer site menus`.
- A config import refuses a menu link whose path the menu form would refuse:
  one that is neither a path beginning with `/` nor a whole `http`, `https` or
  `mailto` address.

**What to do:** if you load roles from a config set you keep in files, add
`administer menus` to each role in it that has `administer site`. Loading the
old file takes the new permission away again.

**How to find out whether that is you:** `grep -l "administer site$" role.*.yml`
in the config directory. This lists the links an export of today could not load
again:

```sql
SELECT id, menu_name, path FROM menu_link
WHERE path !~* '^(/([^/]|$)|https?://[^/?#]|mailto:[^@?]+@[^?])'
   OR path ~ '[[:space:][:cntrl:]\\]'
   OR path ~* '(^|[/?#])(\.|%2e)(\.|%2e)([/?#]|$)';
```

Give each one an address the form takes, or delete it.

A menu with the machine name `add` keeps working, but its list of links can no
longer be opened, because that address now adds a menu. If a plugin of your own
made a table named `menu`, rename it before the upgrade: the kernel makes one of
that name.

## Every hosted site has its own main menu

**Who this affects:** a network that hosts sites (`TENANT_RESOLUTION_METHOD=host`).
A single site is not changed.

**What changed:**

- The entries plugins register are no longer shown as a hosted site's main
  navigation, on any site or on the main site. A site shows the links of its
  own `main` menu.
- The upgrade gave every site without a `main` menu one: Home, and the posts at `/blog`
  where the site runs `trovato_blog`, in a tile in the Navigation region. A site that
  has a `main` menu is not touched, even one whose links are all hidden. The
  main site is given the same when the first new server starts.
- Every site's `owner` role holds `administer site menus`, which opens
  **Structure > Menus** on the site's own host.

**How to find out whether that is you:** this lists the sites without a `main`
menu, which show the plugins' entries today and will show the new one:

```sql
SELECT machine_name FROM tenant t
WHERE NOT EXISTS (SELECT 1 FROM menu_link m
                  WHERE m.tenant_id = t.id AND m.menu_name = 'main');
```

**What to do:** nothing is required. To keep a link a plugin supplied, add it
to the site's menu. While servers of the previous release still run beside the
migrated database, a site just given its menu shows it twice, in the header and
in the tile; that ends when they stop. A site created by one of them during
those minutes has no menu, and its owner adds the first link.

A theme with a page template of its own needs no change unless its header reads
`menus_by_name.main` without looking at `main_menu_owned` or `main_menu`: it
would then draw the menu beside the tile.

## Tile titles are second level headings, and `cell_width` has a grammar

**Who this affects:** a site with tiles whose own HTML starts its headings at
`h4`, a theme that styles `.tile h3`, and a gather whose display carries a
`cell_width` written by hand or by a configuration import. Nothing has to be
done before the upgrade, and the old version reads the same database.

**What changed:**

- A tile's title is an `h2` where it was an `h3`. The bundled themes draw it at
  the same size as before. Each tile has a **Title heading** setting (`h2`,
  `h3`, `h4` or no title), and what a gather lists in the tile starts one level
  under it. A custom HTML tile whose body starts at `h4` now skips a level under
  an `h2` title: give that tile the `h3` title it had, or raise its headings.
  A theme of your own that styles `.tile h3` should style `.tile__title`.
- `cell_width`, which tells a browser how wide the images in a grid are, is now
  a part of the content region: `1/3`, `1/columns`, or one per breakpoint. The
  old `100vw` and `100vw / columns` keep their meaning, and are rewritten the
  next time the gather is saved. Anything else is read as the whole content
  width, which may fetch an image larger than its cell but never a smaller one,
  and the log has one warning naming the gather. A width you write yourself is
  believed: one that names less than the cell takes gives blurred images. The old release
  ignored a gather's own `cell_width` altogether, so one you wrote takes effect
  now for the first time, and a rollback loses nothing.
- A gather with an exposed filter says "Nothing matches your filters." when a
  visitor's filter finds nothing. It used to show its empty text there. Write
  the new "no matches" text in the gather builder to say something else.

**How to tell whether you have a `cell_width` of your own:** export the
configuration and search it.

```sh
trovato config export ./config
grep -rl cell_width ./config
```

An empty answer means there is nothing to look at.

## Plugins: form alterations, raw answers, reserved paths and page templates are narrower

**Who this affects:** a site running a plugin that is not in this repository
and that alters kernel forms, serves raw HTML or JavaScript, declares routes
under `/user`, `/admin`, `/api` or another kernel prefix, or ships page
templates. The plugins in this repository need nothing.

**What changed:**

- `tap_form_alter` may still add, reorder and relabel elements, but a change to
  a form's `action`, `method`, `enctype` or `target`, to the type or name of an
  element the kernel built, a hidden input's value, or a removed kernel element
  is taken back and logged. An element may not carry `formaction`, `formmethod`,
  `formenctype`, `formtarget`, `form` or `hidden`. The account forms (ids
  starting `user_`) take no alteration at all. The form a plugin is handed no
  longer carries the CSRF token. A kernel element moved under a text field or
  a button, or disabled, is put back. A prefix, suffix or markup element a
  plugin writes is cleaned: it keeps text, links, `class`, `id`, `data-*` and
  a `button` of type `button` or `submit`, and loses scripts, inputs and
  inline styles.
- The policy is `form-action 'self'`: a form whose answer redirects to another
  site is blocked by the browser. A plugin route that answers a form post with
  a redirect off the site needs a page with a link instead.
- A raw plugin answer with a JavaScript content type is a 500. A raw HTML, SVG
  or XML answer is sandboxed: no script runs and no form in it posts. A plugin
  page that needs either answers with `ApiResponse::themed`, which renders in
  the site theme under the site's policy, or with a kernel built form
  (`ApiResponse::with_form`).
- A plugin route is skipped when the kernel serves its path under any method,
  when its path starts with a parameter (`/{section}/x`),
  when it is under `/user`, and when it is under another kernel reserved prefix
  without a segment naming the plugin (`/admin/config/my-plugin/...` for
  `my_plugin`).
- A plugin template whose name starts `page`, `html` or `maintenance` is not
  loaded.

**How to find out:** after the upgrade, search the log for `refused a plugin's
form alteration`, `discarded a plugin's alteration of an account form`,
`refused a plugin's raw response`, `skipping plugin route` and `refused a
plugin template`, each of which names the plugin. `trovato plugin list` and
the plugin admin page (`/admin/plugins`) also list every skipped route with
its reason.

## Every file belongs to a media item: planned downtime

**Who this affects:** every site. The upgrade needs planned downtime, and it
cannot be undone by putting the old version back.

**What changed:**

- Every permanent file now belongs to one media item: an image, a document, a
  video or an audio item. The upgrade makes the items: titled with the file's
  name, authored by the person who uploaded the file, and carrying its alt
  text. A file whose uploader has no account on its site gets that site's
  `system` account as the author. An image with no alt text, or marked
  decorative with an empty one, starts unpublished. That hides it nowhere: a
  file still shows wherever an item uses it. Temporary uploads are left alone.
- Items of the `media` content type that `trovato_media` used to add become
  media items in place, with their ids and revisions. The plugin adds that
  content type to no new site. If the last release made an image item for a file
  that an old `media` item already had, and nobody changed or used it, that item
  is removed.
- The media permissions have new names, and every role that held an old one
  holds the new one: `create media content` is `create media`, `edit media
  content` is `edit any media`, `delete media content` is `delete any media`,
  and `view media content` is gone. Roles with `access files`, roles that write
  content, and each site's `owner` are also given the media permissions that
  match what they could do with files before. Check them under
  **People > Permissions**; a role that is not to have one can have it taken
  away.
- The public grid at `/media` is gone, and so is its gather `media_browser`, so
  the address answers 404. The media library will take it in a later release.
  Remove any menu link to it.
- A published item of the old `media` type that no other item uses is no longer
  public, and neither is its file: a media item shows through the items that
  use it, and has no public page of its own. An image placed only in a tile, by
  its address, is one. The upgrade warns with the number of such items.
- A file is served to whoever may see its media item: to anyone who may view an
  item that uses it, to the media item's author, and to every role with
  `administer media`, `edit any media` or `access media overview`. Those roles
  open the files of every media item of the site, the pictures in drafts and in
  private groups included. A file no media item owns, such as an upload nothing
  uses yet, stays with its uploader and the roles with `access files`. A role with `access files` had that already; each site's `owner`
  role gains it. A page that shows an item of the old `media` type through a
  reference field keeps its picture for visitors, as long as the media item is
  published and in no group.
- Behind a CDN, the answers for public files and images carry a cache tag, and
  unpublishing or deleting a media item, or deleting its author's account,
  purges its files. A copy a CDN stored before the upgrade has no tag: it stays
  until it expires, or until you purge everything.
- If a site had a content type of its own named `image`, `document`, `video` or
  `audio`, it is untouched, and the media type is named `media_image` and so
  on. The upgrade warns about it.

**What to do:**

1. Take a backup of the database.
2. Stop every server, then run `trovato migrate` with the new version and start
   it. The old version refuses to become ready once the new one has migrated.
   Files are moved in batches of 10,000. If the upgrade is interrupted, run it
   again: it starts over from the first file, and what was already moved stays
   moved.
3. If it fails on its last check, it names what is wrong. Correct it and run
   it again.

There is no need to run `trovato references rebuild` after this upgrade: it
fills the index of which items use which, including images placed in text by
their `/files/` address.

## A moderation workflow with a state nothing leads to is no longer used

**Who this affects:** a site that has imported a `moderation.workflows` variable
of its own, and any site that imports content over items of a moderated type. A
site with only the shipped `editorial` workflow, no such imports and no stages
needs nothing.

**What changed:**

- Every state of a workflow must be reachable from its `default_state` by its
  transitions. `config import` refuses a workflow that breaks this, and one
  already stored is not used: saves of its types' items are refused, naming the
  problems, until it is corrected. The same goes for a type that names a
  workflow the site does not have. Pages show the `editorial` states meanwhile,
  and the log says why.
- A save that names no `moderation_state` on a workflow of the site's own is
  refused when it would publish or unpublish the item, or would move it a step
  further every time it is sent. So is one that sends the `status` the item
  has, unless the workflow lets the item stay in its state: sending `status: 1`
  for a published item no longer starts a draft of it. It used to be made. Name
  the state.
- `trovato import`, and an `item` in `config import`, used to store the status
  of a moderated item whatever its workflow said. A changed item now needs a
  transition, for instance `published` to `published` to change a published
  item's text. A record without one fails, and so does the import. It also
  fails for an item with a draft waiting beside its published version, and,
  with `--as`, for a new item the person could not have moved to its status.
  `config import` finds these before it writes anything, and with `--dry-run`.
- The first edit of an item in a stage leaves the state the item is in. It used
  to take every unpublished item for a draft, so an archived item could be
  drafted in a stage without the permission to restore it. This one holds for
  `editorial` too.

**How to find out:** export the variable with `trovato config export` and import
it again into a copy of the site running this version. The import lists every
problem. Add a transition into the state it names, or remove the state.

## OAuth is for people's clients now: old tokens, `client_credentials` and some redirects end

**Who this affects:** a site with `trovato_oauth2` enabled and `JWT_SECRET` set
that has a program getting tokens from `/oauth/token`. No other site needs to do
anything, but every site with both now lets MCP clients connect by address: see
the last point.

**What changed:**

- Access and refresh tokens issued before the upgrade are refused. A client asks
  again.
- The `client_credentials` grant is gone. A token always stands for a person who
  consented. Give a program that acts for nobody an API token of an account made
  for it (`/user/tokens`).
- An access token used to carry its user's permissions unscoped. It now carries
  a scope the person chose (`content:read`, `content:write` or `full`), lasts an
  hour, and works only at `/mcp`, for reading under `/api/`, and at
  `POST /api/v1/tools/{name}`, where a write becomes a proposal. A program that
  wrote through another route with an OAuth token needs an API token.
- `/oauth/authorize` answers a person with a page asking them to consent,
  instead of a code at once, and refuses a request with no PKCE `S256`
  challenge, for a client with a secret too.
- A redirect address must be `https`, or `http` on `localhost`, `127.0.0.1` or
  `[::1]`. A configured client with any other is refused.
- A refresh token works once. Its replacement is in the answer; using the old
  one again ends the sign in.
- `/oauth/token` and `/oauth/revoke` answer errors as
  `{"error": "invalid_grant", "error_description": "..."}` (RFC 6749), not in the
  site's own error shape.
- `/mcp` answers a missing or refused token with a longer `WWW-Authenticate`
  value, `Bearer resource_metadata="..."`, where it was the word `Bearer`.
- Any MCP client may register itself at `/oauth/register`. It can do nothing
  until a person signs in and allows it.

**What to do:** set `SITE_URL` to the exact address people use, since tokens and
metadata name it. Change it and every client connects again. To keep new clients
out, clear "Let apps register themselves" at `/admin/config/oauth`, which takes
the permission "administer oauth clients".

**How to find out:** `SELECT client_id, redirect_uris, grant_types FROM
oauth_client;` lists the clients you configured. Look for `client_credentials`
and for a redirect that starts with neither `https://` nor a loopback `http://`.

## A site's own comment template must print `comment_form`

**Who this affects:** a site whose theme or `TEMPLATES_DIR` overrides
`elements/comments.html` with a template that prints `csrf_token` anywhere,
or a site form of any kind that posts a comment with its token in `_csrf`.
Either is enough; the two changes below are independent. A site using the
stock comment template needs nothing.

**What changed:** the two deprecated aliases kept since 0.106.0 (the
v0.106.0 note below promised their removal in 0.107.0, and the v0.107.0 note
deferred it) are gone:

- The comment thread's context no longer carries `csrf_token`. A template
  that prints it fails to render for every viewer who may post: someone
  holding `administer site` sees a notice in the thread's place and the site
  log names the template, everyone else sees the page without the thread.
  The page level `csrf_token` that headers and the logout form use is
  unchanged.
- The comment submit route (`POST /api/v1/item/{id}/comments`) no longer
  reads `_csrf`. A form post whose token is only in `_csrf` is refused as a
  post with no token is, and nothing is written.

**What to do:** replace a hand written comment form with
`{{ comment_form | safe }}` (it is in the context only when `can_comment`),
which carries the pipeline's `_token` and `_form_build_id` and reaches
plugins' `tap_form_alter`, and take every other `csrf_token` out of
`elements/comments.html`.

**How to find out:** `grep -n "csrf_token" <your templates>/elements/comments.html`
finds a comment template that still prints the token, and
`grep -rn "_csrf" <your templates>` finds a form that still posts it. Change
both before upgrading.

## Administrator is an ordinary role, not a flag on the account

**Who this affects:** every install. This migration is named `incompatible`:
the release before it reads the dropped `users.is_admin` column on every
account load, so it cannot serve on the new schema, and the upgrade needs the
brief downtime that comes with stopping the old release, migrating and starting
the new one. A rollback across it refuses to start rather than run with every
administrator demoted.

**What changed:** `users.is_admin` is gone. A role
carries an `is_admin` property ("Administrator role: has every permission" on
the role form), and a user holding any such role has every permission. Nothing
else grants every permission: no flag, no user id, no first account. The
migration adds `roles.is_admin`, creates a role named `administrator` with it
set (a role already named that is reused and given it), gives that role to
every account that had `users.is_admin`, and drops the column. Existing
administrators become `administrator` role holders automatically, and nobody
gains or loses a permission. A role listed on every role keyed screen (the
role list, the permission grid, AI budgets) now includes `administrator`; its
AI budget row, for one, is read for administrators like for anyone else.

A change that would leave no active user holding an `is_admin` role is
refused with its reason: taking the role from the last such user, blocking or
deleting them, deleting the last such role or unticking the property. If an
operator is ever locked out, with shell access run
`trovato user grant-role <username> administrator`. If a role named
`administrator` already had members who were not administrators, the migration
leaves it alone and gives the administrators a new role named
`site administrator` (or that name with a number); grant that role instead,
found on the role list as the one with the every permission setting.

**Check before upgrading:** nothing is required. To see who will hold the role (on the release before this one, since the column is gone after):
`SELECT name FROM users WHERE is_admin AND id <> '00000000-0000-0000-0000-000000000000';`.
On a hosted network a network role with `is_admin` grants nothing on a site's
host, exactly as the flag did not; a site's own roles are unchanged and none
carries the property. A `config export` now writes `is_admin` for each role,
and a `config import` of a file without it leaves a role an ordinary one.

## The plugin runtime is wasmtime 51.0.2

**Who this affects:** every site, and nobody has to do anything. Wasmtime
51.0.2 fixes three advisories published against 51.0.1: RUSTSEC-2026-0691 (a
nested Wasm entry on an async fiber got a fresh stack limit, so a plugin could
abort the host), RUSTSEC-2026-0692 (in the Winch compiler, `table.copy`,
`table.fill` and `table.init` desynchronised the native stack pointer) and
RUSTSEC-2026-0693 (garbage collection on another thread missed Wasm stack roots
and could corrupt the GC heap). Trovato compiles plugins with Cranelift, never
Winch, so the second was not reachable here. The minimum Rust version stays
1.97.0, so a site that builds from source needs no new toolchain.

## The HTML sanitizer is ammonia 4.2.7 (RUSTSEC-2026-0716)

**Who this affects:** a site with a text format of its own whose allowed tags
include both `math` and `set`, and that allows `href` on `set` with any value.
Such a format let a `javascript:` link through, and upgrading stops it. A format
that lists the values `href` may take, such as `href="https://*"`, already
refused the link, and no format Trovato ships allows either tag.

**What to do:** nothing, unless your site has such a format and keeps rendered
pages, which may still hold a link from before the upgrade. Once every server is
upgraded:

- With `PAGE_CACHE_TTL` over 0, run `trovato cache clear`.
- With `EDGE_CACHE_S_MAXAGE` over 0, purge everything from the CDN: at the CDN
  itself, or under "Purge the CDN" on `/admin/config/performance` when a purge
  plugin is enabled. `trovato cache clear` does not reach a CDN.

## Tag pages page by cursor; run `trovato aggregates rebuild` once

**Who this affects:** every site with tag pages (a gather that lists the
items holding one tag, newest first, such as `/blog/tag/{tag}`), and anyone
who links to a numbered page of one.

**What changed:** the migration `20261231003402_item_aggregate` adds two
tables, both written by every item save: `item_aggregate`, maintained counts
of items (its first count, `tagged`, is the published items holding each
tag), and `item_tag_index`, the ordered list of each tag's published items. A
tag page now reads that list by cursor: it shows "Previous" and "Next" links
and no page numbers and no total ("Showing 1 to 10 of 42" is no longer drawn
on it, and a `{total}` in its title is empty), and runs no count. A link to
`?page=3` of a tag page shows its first page. The tags admin screen shows
holders of `administer categories` each tag's published items and can order
the tags by them.

**What to do:** the tables are created empty. After upgrading, run once

```
trovato aggregates rebuild
```

to index and count the items already stored. Until it has run, tag pages list
only the items saved since the upgrade. It runs online and can be run again at
any time. The previous release never reads the tables, so a rollback needs
nothing; it does not write them either, so after upgrading again, run the
rebuild again. See [docs/cli-reference.md](docs/cli-reference.md#trovato-aggregates-rebuild).

## A site's owner administers the site's own group types

**Who this affects:** a hosted network (`host` mode) with sites. A single
site install is unchanged.

**What changed:** the migration `20261231003365_site_group_types` gives every
existing site's `owner` role the new permission `administer site group types`,
and a new site's owner is seeded with it. With it, on the site's own host, the
owner lists, adds and edits the site's own group types and their roles through
the `trovato_groups` type screens; each type the site adds gets the site's own
item type. `administer group types` stays network only. To withhold group
types from a site's owner, remove it after upgrading: `trovato site role
remove <site> owner --permission "administer site group types"`.

## Page builder ids carry the `pb-` prefix

**Who this affects:** a site with page builder pages whose components write an
`id` (the standard Accordion does) that something outside the page's own HTML
refers to: an external link or bookmark with a `#fragment`, a theme stylesheet
or script that selects such an id, a test that looks for one. To find out
whether this concerns you, search your themes and plugin templates for the ids
your components write.

**What changed:** the page builder's sanitizer used to drop every `id`, and now
keeps them with the prefix `pb-` added: `id="pricing"` is rendered
`id="pb-pricing"`. The values of `aria-controls`, `aria-labelledby` and
`aria-describedby`, and an in page `href="#pricing"`, get the prefix too, so a
reference still points at its target. A link into one of these anchors from
outside the page must name the prefixed id (`/about#pb-pricing`); before this change the id was dropped from the page, so no such link could have landed anywhere, and a link written in the expectation of the plain id needs the prefix. Nothing is
stored differently: the page JSON is unchanged, and the prefix is added when
the page is drawn.

## Roles have a machine name and a label; this upgrade needs downtime

**Who this affects:** every install. The migration is named
`20261231003401_incompatible_role_machine_names`, so a binary from before it
refuses to start on the new schema and the upgrade cannot be rolled over with
the old and new servers running side by side. Stop the servers, deploy, and
start them.

**What changed:** a role's name used to be both what people read and what
everything else found it by. Now each role has a **machine name** (lowercase
letters, digits and underscores, fixed for good) and a **label** (what people
read, free to change). Renaming a role, a built in one included, changes only
the label. The two built in roles are `anonymous` and `authenticated`.

**What the migration does:** it gives every role a machine name made from its
current name (lowercase, other characters become underscores, a number is added
when two names would collide, the older role keeping the plain one) and keeps
the current name as the label. It then rewrites every stored reference that
used the old name: the site roles a group role is mapped from, the upload
limits, the AI token budgets, the `rate_limit.<bucket>.<role>` settings and the
roles a tile is shown to. A network role named like a built in one is merged
into it when it grants nothing the built in role does not; otherwise it stays
and gets a suffixed machine name. Nobody gains or loses a permission.

**The AI budget table** had listed a role "authenticated user" and a second,
invented "authenticated" column. The migration merges the two stored limits
into one `authenticated` limit, keeping the more generous (`0`, unlimited,
wins).

**Before you upgrade, find out what changes for you:** list your roles at
`/admin/people/roles`, or run `trovato config export` and read the `role.*.yml`
files. The machine name of each role will be its name in lowercase with
underscores; the migration prints a notice for each one it derives.

**What you must change yourself:**

- Environment variables for per role rate limits are read as written. Rename
  `TROVATO_RATE_LIMIT_<BUCKET>__ANONYMOUS_USER` to `...__ANONYMOUS` and
  `...__AUTHENTICATED_USER` to `...__AUTHENTICATED`, and any other role's to its
  machine name in upper case. The `rate_limit.*` site settings are rewritten for
  you.
- `trovato user role-add`, `role-remove` and `trovato import` user files name a
  role by machine name. A role that was `editor` is still `editor`.
- Config files: a `role.<id>.yml` now carries `machine_name` and `label`. A
  file with only `name` still imports, as a label, and the machine name is
  made from it. A file that names a stored role with a different machine name
  is refused.
- A site's role is named by its machine name too: `trovato site role` takes
  lowercase letters, digits and underscores, so a new role named `Editor` is
  refused. A site role that already exists keeps working under the machine name
  the migration gave it (`Editor` became `editor`), and `trovato site role
  editor ...` adds to it.
- A plugin that compared the roles of a user to "anonymous user" or
  "authenticated user" must compare to `anonymous` and `authenticated`.

## Themes declare their regions

**Who this affects:** sites with a theme of their own that reads
`header_tiles`, `navigation_tiles`, `sidebar_tiles` or `footer_tiles` in its
templates, and sites with tiles in Content top or Content bottom.

**What changed:** a theme's regions are declared in its `theme.toml`
(`[[regions]]`) and every theme has the standard twelve. The page context gains
`regions` (the tiles' HTML by region name) and `region_list`. Tiles placed in
Content top or Content bottom, which were saved and never shown, now show.
`page.html` wraps the main column and the sidebars in one layout, and
`page--front.html` fills the `page_body` block inside it instead of replacing
`content`, so the front page now draws its sidebars and Content tiles too.

**What to do:** nothing yet. The four `*_tiles` variables are still filled in
this release and are removed in the next; move a theme's templates to
`regions.sidebar` and the like, or to `{% include "elements/region.html" %}`,
before then. A theme that overrides `page--front.html` with its own `content`
block keeps working as before. To find out whether you have tiles that will
now appear: `SELECT machine_name, region FROM tile WHERE region IN
('content_top', 'content_bottom') AND status = 1`.

## Scanning every stored file through a plugin: the `file.scan` slot

**What changed.** Every file the file service stores (an upload on any route, a
config import, `trovato import`) now passes through the new `file.scan` provider
slot after metadata stripping and before it is written. One migration adds the
nullable `file_managed.scan_verdict` and `scan_provider` columns (expand only; a
rollback leaves them in place). Four settings are new and all optional:
`SLOT_FILE_SCAN` (`builtin`), `FILE_SCAN_ON_ERROR` (`refuse`),
`FILE_SCAN_OVERSIZE` (`refuse`) and `FILE_SCAN_MAX_BYTES` (5 MiB).

**Who it affects.** Nobody, unless you choose a provider: with the default the
built in provider answers clean, nothing is sent anywhere, and a file stored now
records `clean` by `builtin`. Files stored earlier have neither column set and
are not rescanned. A site that names a plugin sends it every file it stores when
the plugin asks for bytes, which is a privacy decision to take first, and the
defaults are strict: a scanner outage refuses uploads until you set
`FILE_SCAN_ON_ERROR=accept`.

**What to check first.** Nothing is required. `FILE_SCAN_MAX_BYTES` above the
most a plugin can be handed (6,242,304 bytes) stops the server at startup,
naming the most. A chosen plugin that is missing, disabled, does not offer the
slot or declares the `db` or `mail` host interface stops it too.

## Upgrading with no downtime, and rolling back

These hold for every release from the one that added `trovato migrate` on.
The design is [docs/design/upgrades-and-probes.md](docs/design/upgrades-and-probes.md);
the step by step procedure is [docs/deployment/upgrades.md](docs/deployment/upgrades.md).

### Expand, then contract

**Every migration leaves the previous release working.** While the migration
step runs, the previous release is still serving. After it, the previous
release is what a rollback redeploys. A migration that breaks it turns an
upgrade into an outage and a rollback into a restore from backup.

Fine at any time (expand):

- a new table, view or function;
- a new column that is nullable or has a `DEFAULT`;
- a non-unique index on an existing table built `CONCURRENTLY`, as the only
  statement of a kernel migration whose first line is `-- no-transaction`
  (Postgres runs a file of several statements as one transaction block, where
  `CONCURRENTLY` fails), and without `IF NOT EXISTS`. A failed or cancelled
  build leaves an INVALID index under its name; the retry then fails on it
  loudly, and the fix is `DROP INDEX CONCURRENTLY <name>;` by hand (the name is in
  the error), then
  `trovato migrate` again. (Plugin migrations always run in one transaction,
  so a plugin index on an existing table needs a contract marker. A `UNIQUE`
  index on an existing table is a new constraint and needs one too.)
- inserting or updating rows the previous release reads the same way.

Only in a later release, after no released code reads or writes the object
(contract): dropping a table, column, view, function, type, index or constraint
(the previous release's `ON CONFLICT` writes need its unique ones); renaming a table
or column; changing a column's type; `SET NOT NULL`; adding a `NOT NULL` column
without a `DEFAULT`; removing a column's `DEFAULT`; adding a constraint;
`TRUNCATE`; a plain or unique `CREATE INDEX` on a table that already exists. A
`DROP INDEX CONCURRENTLY`, like a concurrent build, needs a `-- no-transaction`
kernel file of its own.

A rename takes three releases:

```sql
-- 0.108.0: add the new column; 0.108.0's code writes both and reads the old one.
ALTER TABLE item ADD COLUMN summary TEXT;
UPDATE item SET summary = teaser WHERE summary IS NULL;   -- if it is small; see below

-- 0.109.0's code reads `summary` only. No migration.

-- 0.110.0: drop the old column, naming the release that stopped using it.
-- trovato:contract 0.109.0: item.teaser unread since 0.109.0
ALTER TABLE item DROP COLUMN teaser;
```

A `NOT NULL` column: add it with a `DEFAULT` (fast on Postgres 11 and later),
or add it nullable, backfill, and add the constraint in a later release with a
marker.

**Backfills.** A migration that rewrites rows runs while the site serves.
Keep it to about one second of row locks on any table the site writes,
measured on the largest install. Anything bigger goes in batches of at most
1000 rows, each its own short transaction, from cron or the queue. Add the
column in one release, backfill, then constrain or drop in a later one.

**The rule is checked.** `cargo test -p trovato-kernel --lib migration_rule`
(run by `./scripts/pre-commit-check.sh` and CI) refuses a contract statement in
a new kernel or plugin migration unless the comment lines at the top of the
file carry `-- trovato:contract <release>: <reason>`, naming a release older
than the one being built (the checker cannot see tags; whether that release really stopped
using the object is the reviewer's question).

**Before 1.0.0, when a release cannot keep the previous one working**, name the
migration `<version>_incompatible_<description>.sql`. Older binaries refuse to
start on a schema that holds it (with `MIGRATE_ON_START=false`, to become
ready), so that release needs planned downtime and cannot be rolled back by
image. Its `UPGRADING.md` entry must say so.

**From 1.0.0 on there is no such release and no downtime path.** The rule
refuses a kernel or plugin migration named `_incompatible_`, marker or not, and
`deploy/aws/scripts/deploy.sh` has no way to stop the servers first. Every
change is staged across releases: add the new shape and write both, switch
reads to it, and drop the old shape a release later. A removed column that holds
sensitive data is scrubbed (set to `NULL` in a batched job) in the release that
stops reading it, rather than left until the release that drops it.

**A migration waits at most a second for a table lock.** `trovato migrate` and
the server's own start time migrations give a statement one second to get its
table lock. A statement that cannot is cancelled, so no query on that table
queues more than about a second behind its wait, and tried again in a fresh
transaction, up to 20 tries in all, with a random, doubling backoff (100 ms,
capped at 5 s). A migration that is out of attempts fails, naming, when
Postgres could be asked during the wait, the table it waited for and the
transaction holding it, and the serving release is untouched. `--lock-timeout`, `--lock-attempts` and `--retry-backoff-ms` change
these. Once a statement has its lock, the table waits until the migration's
transaction commits, so a migration keeps the work under an exclusive lock
short and leaves backfills to a batched job.

### Skipping releases

`trovato migrate`, and a server that migrates as it starts, go from one release
to the next. A schema that is further behind is refused before anything is
applied, because servers of the old release may still be running on it. The
message names the releases to go through, in order. To take them all at once,
within one major version:

```sh
# stop every server, take a backup, then with the new release:
trovato migrate --servers-stopped
```

A new major version upgrades only from the last release of the one before it,
with or without the flag. After skipping releases, the way back is the backup:
the schema supports only the release just before the new one. `trovato migrate
--check` says whether a release may migrate the schema, and changes nothing. A
site upgraded from a release that did not record its version yet is not refused.

### Rolling back

**Redeploy the previous image or binary. Never roll back the schema.** There
are no down migrations. The previous release runs on the newer schema: it
accepts migrations it does not know unless one is marked incompatible.

- Kubernetes: `kubectl rollout undo deployment/trovato`, then
  `kubectl rollout status deployment/trovato`.
- One server: reinstall the previous binary and restart it. With the default
  `MIGRATE_ON_START=true` it finds nothing to apply and starts.

When the newer release is fixed, upgrade again. If the fix is a later release,
stop the servers before you migrate: the rule above goes by the schema's release,
and the servers run an older one. `deploy.sh` refuses this by itself.

**Not past a security release.** The entry of a release that fixes a security
hole has the line `Rollback floor: yes`, alone. Once that release has migrated
the schema, an older server, from 0.108.0 on, does not become ready, and
`rollback.sh` refuses its image. Go forward to a fixed release instead.

## v0.107.0 — 2026-12-16

### Three migrations end rollback by image

**Who is affected:** every install. Read this before any other note here.

Three migrations in this release cannot be undone by going back to the
0.106.0 image. Plan the upgrade as one way:

- `20261231003100_incompatible_site_replaces_blog` renames tables,
  permissions and policy values, and is marked incompatible, so a 0.106.0
  binary refuses to start on the upgraded database. Stop every server
  before you migrate. See the note below on
  the renamed commands, paths, permissions and tables.
- `20261231000100_incompatible_groups_per_tenant` changes the key the
  previous release's group type save names. A 0.106.0 binary refuses to
  start on it. See "Groups are per site: planned downtime" below.
- `20261231002300_user_tenant` moves accounts to the site they belong to and
  makes names and addresses unique per site. A 0.106.0 binary still starts,
  but its account lookups have no site condition, so it can pick the wrong
  account or have a write refused. Do not roll back to it. See "Every
  account belongs to one site" below.

Rolling back past any of them means restoring the database from a backup
taken before the upgrade. Take one. Every other migration in this release
keeps the previous release working, by the rule above, so on its own it does
not stop a rollback by image.

### Search by meaning needs the `trovato_semantic` plugin

**Who is affected:** a site that uses semantic Gather filters or stores
embeddings. **Check before you upgrade:** whether a Gather filters by
similarity, or `item_embeddings` holds rows.

**What changed.** The embedding and vector code moved out of the kernel into
the optional `trovato_semantic` plugin, which is off by default. With it off,
a semantic Gather shows an administrator an error naming the plugin and shows
everyone else no rows, and a save queues no embedding. Stored embeddings are
kept and are not dropped. The per type "embed when saved" setting and the
`/admin/embed/status` and `/admin/embed/backfill` endpoints are gone; the
plugin's screen under Search settings replaces them.

**What to do.** Turn the plugin on with the upgrade, from `/admin/plugins`
once a server of this release is running, or before that with
`trovato plugin install trovato_semantic`, which records it as installed and
enabled whether or not a server has seen it yet (servers apply it on
restart). `trovato plugin enable` refuses a plugin that is not installed, and
this one is new, so it is not. It copies the embed status once into its own `item_embed_state` table, and
every item now embeds from its queue.

### `filtered_html` keeps code highlighting markup

**Who is affected:** every site whose `filtered_html` format is still the
original seed.

**What changed.** The migration
`20261231000600_filtered_html_highlighting_classes` lets that format keep
`span` and `div`, and the highlighting classes `language-*` and `hljs` on
code blocks and `hljs-*` on spans. Every other class, `style` and every
script vector are still removed. A site that edited its `filtered_html`
keeps its own lists and nothing changes for it.

**What to do.** Nothing. To get the same highlighting on an edited format,
add `code: class="language-* hljs"`, `pre: class="language-*"` and
`span: class="hljs-*"` to Allowed attributes, and `<span>` to Allowed HTML
tags, on the formats admin page.

### Deleted accounts are recorded for restored backups

**Who is affected:** every install that restores backups.

**What changed.** The migration `20261231001800_erased_account` adds the
erasure ledger: the bare id of each deleted account and the time, and
nothing else. It is pruned after `ERASURE_LEDGER_RETENTION_DAYS`, 400 by
default.

**What to do.** Keep `ERASURE_LEDGER_RETENTION_DAYS` longer than the age of
your oldest backup. The ledger lives in the database, so a restored backup
brings back its own copy, which lacks every account deleted since. Before
restoring over a live database, save its `erased_account` table with your
database's dump tool and load it back after the restore. Keep a separate,
frequent dump of that table too, for a restore after the live database is
lost. Then run `trovato user replay-erasures`. See
[docs/deployment/data-retention.md](docs/deployment/data-retention.md).

### Timers set before the upgrade stay network timers (hosted installs)

**Who is affected:** installs in `host` tenancy mode whose plugins set
timers from a site's host, such as `trovato_scheduled_publishing`. A single
site and `header` mode are unchanged.

**What changed.** The migration `20261231002400_background_fairness` adds
`scheduled_timer.tenant_id`, the site that set a timer. It does not fill it
in, so every timer stored before the upgrade belongs to the network. A plugin
on a site now reads, replaces and cancels only its own site's timers. It
cannot see or cancel a timer it set before the upgrade, and setting one of
the same name is refused, because timer names stay unique per plugin until a
later release. The old timer still fires, on the network's scope.
`trovato_scheduled_publishing` logs that it could not set the timer, and its
cron sweep applies the date instead, at the next cron run rather than to the
second.

**What to do.** Nothing is lost. To let a site's plugin set its own timers
again, cancel the old ones on `/admin/reports/timers` once their work is no
longer needed, or let them fire and finish.

### The comment template aliases are not removed yet

**Who is affected:** a site whose theme draws its own comment form in
`elements/comments.html`.

The v0.106.0 note below said `csrf_token` in the comment thread context and
the `_csrf` field on the comment submit route are removed in 0.107.0. They
are still there in 0.107.0 and behave as that note says. They will go in a
later release, so move to `{{ comment_form | safe }}`, or post the
pipeline's `_token` and `_form_build_id`, as that note says.

<!-- guard: the old names, for upgrading -->
### Site replaces blog: commands, paths, permissions, tables and a manifest key

**Who this affects:** every install that runs `trovato blog`, passes
`--blog`, links to `/admin/network/blogs`, grants a permission naming a
blog, sets `MAIL_BLOG_*` or `QUEUE_BLOG_CONCURRENCY_CAP`, or runs a plugin
whose manifest declares `blog_tables`. The blog content type, its listing
and `/blog` are unchanged.

**What changed:** a hosted site is a site everywhere, and nothing accepts
the old names:

- `trovato blog ...` is `trovato site ...` (`create`, `member`, `role`,
  `domain`, `disable`, `enable`, `plugin`); `trovato blog` is an unknown
  command. Every `--blog <machine_name>` option is `--site`, and
  `trovato plugin blog-tables` is `trovato plugin site-tables`.
- `/admin/network/blogs` and everything under it is `/admin/network/sites`;
  the old paths answer `404`.
- The permissions `administer blog gathers`, `administer blog item types`,
  `administer blog members`, `administer blog plugins`, `administer blog
  text formats` and `view own blog mail` are `administer site ...` and
  `view own site mail`; the upgrade renames every grant (a role that held
  both names keeps one), and `trovato site role add` refuses an old name,
  naming the new one.
- The tables `blog_item_type`, `blog_text_format` and `plugin_blog_policy`
  are `site_item_type`, `site_text_format` and `plugin_site_policy`, with
  their indexes, constraints, triggers and functions; the plugin policy
  `blog_choice` is `site_choice`, and a plugin turned on by a site is
  recorded as set by `site`. The plugins `trovato_book`,
  `trovato_content_translation`, `trovato_doc_ingest` and
  `trovato_content_locking` each add a migration that re-creates their
  tenant trigger function with its variable renamed; it behaves as before.
- `MAIL_BLOG_DAILY_LIMIT`, `MAIL_BLOG_HOURLY_LIMIT`,
  `MAIL_BLOG_TRANSACTIONAL_HOURLY_LIMIT` and `QUEUE_BLOG_CONCURRENCY_CAP`
  are `MAIL_SITE_...` and `QUEUE_SITE_CONCURRENCY_CAP`. An old variable is
  ignored, so the default applies until it is renamed.
- A plugin manifest's `[capabilities] blog_tables` is `site_tables`; a
  manifest still naming `blog_tables` is refused at load with the new name.

**The upgrade needs downtime.** The migration
(`20261231003100_incompatible_site_replaces_blog`) is marked incompatible,
so the previous release refuses to start against the upgraded database. Stop every server, run `trovato migrate` with the new
binary, then start the new release.

**Check before upgrading:**

```sh
grep -rnE 'trovato blog|--blog|blog-tables|/admin/network/blogs|MAIL_BLOG_|QUEUE_BLOG_' <your scripts, units, env files>
grep -rn 'blog_tables' <your plugins>/*.info.toml
```

and change each hit to its new name, together with the upgrade.
<!-- /guard -->

### A site's own name, slogan, front page and plugin settings (hosted installs)

**Who this affects:** installs in `host` tenancy mode only. A single site and
`header` mode are unchanged.

**What changed:** a site's `/` serves the site's own `site_front_page`, and
with none the site's own promoted items. It no longer tries the network's
`site_front_page` first, so a site that showed the network's front page
(an alias that also exists on the site) shows its own listing after the
upgrade. `trovato config import --site` now stores a site's `site_name`,
`site_slogan`, `site_front_page` and the variables of the plugins it runs,
which it skipped before; mail sent from a site carries the site's name.

**Check before upgrading:** for each site, ask a server on the current
release for the site's `/`, sending the site's host name, and compare it
with the network's:

```sh
curl -s -H 'Host: mysite.example.com' http://127.0.0.1:3000/ | grep -o '<title>[^<]*'
curl -s -H 'Host: trovato.site' http://127.0.0.1:3000/ | grep -o '<title>[^<]*'
```

(the server's own address and port; through the proxy,
`curl -s https://mysite.example.com/` does the same). If a site shows the
network's front page and should keep it, give the site its own
`site_front_page` with `trovato config import <dir> --site <machine_name>`
after upgrading.

### Each site's own anonymous and authenticated roles (hosted installs)

**Who this affects:** installs in `host` tenancy mode only. A single site and
`header` mode are unchanged.

**What changed:** on a site's own host, what a visitor holds for being
anonymous and what an account holds for being signed in now come from the
site's own `anonymous user` and `authenticated user` roles, not the network's.
The network's two roles still grant their network only permissions (`use ai`,
for example) on every site, and roles assigned to an account network wide
still apply on every site.

**Existing sites keep today's grants.** The upgrade's migration
(`20261231002100_blog_implicit_roles`) gives every existing site both roles,
each holding what the network's role of that name grants today that a site
role may hold, and adds a trigger that does the same for every site inserted
from then on, including one the previous release creates while both run
during a rolling upgrade. Unless a site already has a role of its own named
`anonymous user` or `authenticated user`, nothing a visitor or an account may
do on any site changes at the upgrade.

**A site role already named `anonymous user` or `authenticated user`** is
kept, with what it held, and gains the network's grants. From the upgrade on
it is held by everyone on the site's host (every visitor who is not signed
in, or every signed in account), no longer by the members assigned it, so
whatever it held beyond the network's grants reaches everyone there. **To find
out before upgrading** whether any site has such a role, and what it holds:

```sql
SELECT t.machine_name, r.local_name, rp.permission,
       (SELECT COUNT(*) FROM user_tenant_role utr WHERE utr.role_id = r.id) AS members
FROM roles r
JOIN tenant t ON t.id = r.tenant_id
LEFT JOIN role_permissions rp ON rp.role_id = r.id
WHERE r.local_name IN ('anonymous user', 'authenticated user')
ORDER BY t.machine_name, r.local_name, rp.permission;
```

To keep its grants for its members alone, give them to a role of another
name before upgrading (`trovato site role add <site> <role> --permission ...`),
and assign that role to the members (`trovato site member add`). The old
role's grants still reach everyone on the site's host after the upgrade, and
no command in this release removes a site role or takes a grant from one: if
the old role holds something not everyone there may have, hold the upgrade
until a release that can take it away. The upgrade also stops with
an error if a network role is named `anonymous user@<site id>` or
`authenticated user@<site id>` (the storage names the site roles need):

```sql
SELECT name FROM roles WHERE tenant_id IS NULL AND name ~ '^(anonymous|authenticated) user@';
```

Rename such a role before upgrading.

To close a site to outsiders afterwards, take
`access content` (and whatever else) from its two roles; the site role
command that removes a grant (`services::site_roles::remove_permissions`
underneath) follows in a later release, and no admin screen edits a site
role's grants yet. A grant given later to the
network's `anonymous user` or `authenticated user` no longer reaches existing
sites: give it to each site's role as well.

**Plugins on the main site.** A plugin whose policy is `site_choice` or
`operator_assigned` no longer runs on the main site unless it is enabled
for it. **To find out which plugins that is**, run this after `trovato
migrate` and before you start the new release (the upgrade stops the
previous one anyway; see the first section). The table and the command
have these names only once the migration has run:

```sql
SELECT plugin, policy FROM plugin_site_policy
WHERE policy IN ('site_choice', 'operator_assigned') ORDER BY plugin;
```

and, for each one the main site should keep running:

```sh
trovato site plugin enable default <plugin>
```

`required` (the default) and `network_only` plugins run on the main site as
before.

### MCP is served by the site; `trovato-mcp` is gone

**Who this affects:** every site that ran `trovato-mcp` (an MCP client started
it with `kubectl exec -i`, or an installed copy of the binary), and every image
or script that names `/app/trovato-mcp`.

**What changed:** the kernel serves MCP over Streamable HTTP at `/mcp`. The
`trovato-mcp` binary, the `crates/mcp-server` crate and `/app/trovato-mcp` in
the release image are removed. A client no longer needs a shell in the pod or
a database or Redis credential: it needs the site's URL and an API token.

**What to do:** in each MCP client, replace the command that started
`trovato-mcp` with the HTTP endpoint, for Claude Code:

```sh
claude mcp add --transport http mysite https://<site>/mcp \
  --header "Authorization: Bearer <token>"
```

Use the token you already made at `/user/tokens` (the same token works). Other
clients, and STDIO only clients through a bridge, are in `docs/mcp.md`. Remove
the token Secret mounted into the pod for `--token-file`, and any `pods/exec`
role that existed only to launch the server. Behind a proxy, make sure
`/mcp` is forwarded with its `Authorization` header and that responses are not
buffered (the endpoint streams server sent events).

**Also new:** the site setting `mcp_enabled` (on when unset) turns `/mcp` off;
a request carrying an `Origin` that is not the site's host is refused.

**To find out before upgrading** whether you are affected: search your MCP
client configurations and deployment files for `trovato-mcp`.

### Item tools and forms on the invoker

**Who this affects:** sites that call `item_create` through the tool API, MCP or
the Assistant, and scripts that call the JSON item delete route.

- `item_create` is listed for anyone with `access content`; the handler then
  needs `create content` or `create {type} content`, as the forms always did.
  A caller without either is refused before the write policy is asked, so no
  proposal is stored for it.
- The JSON delete of an item the caller may not delete still answers 403 (401
  when signed out); an item that does not exist answers 404.
- JSON error text for item writes now comes from the tool's typed errors.

Nothing to do before upgrading.

### Page builder access

**Who this affects:** every site. Fresh installations enable the
`trovato_page_builder` plugin and get a Landing page content type. An existing
site keeps the plugin state it recorded; a site that never recorded one gets
the new default and so the plugin enabled.

**What changed:** changing a layout now takes the `use page builder`
permission on the item form, on the component list the editor loads
(`GET /api/v1/page-builder/components`) and on every item write, whether or
not the plugin is enabled. Without it, an editor sees the layout read only and
can still change the title and other fields: the stored layout is kept. A
tool write that changes the layout is refused with an error on the field.

**The grant:** the upgrade grants `use page builder` once to every role that
holds `create content`, `edit own content`, `edit any content`, a
`create <type> content` permission, or an `edit own <type>` or
`edit any <type>` permission, so no such role loses a layout it could edit.
Administrators hold every permission already. A role whose edit access comes
only from a plugin rule (a blog post author's right to edit their own post, for
example) is not granted it: select **use page builder** for that role on the
People permissions screen and save.

**To find out before upgrading** which roles the grant leaves out, list them;
any role here whose members edit layouts through a plugin rule needs the
permission granted by hand:

```sql
SELECT name FROM roles r WHERE NOT EXISTS (
  SELECT 1 FROM role_permissions p WHERE p.role_id = r.id AND (
    p.permission IN ('create content', 'edit own content', 'edit any content')
    OR p.permission LIKE 'create % content'
    OR p.permission LIKE 'edit % content'
    OR p.permission LIKE 'edit own %'
    OR p.permission LIKE 'edit any %'));
```

**To keep the old behaviour:** run `trovato plugin disable trovato_page_builder`
to keep the plugin off (no Landing page type, no "Page layout" field choice),
and grant `use page builder` to `authenticated user` to give every signed in
editor the layout editor as before.

### Every account belongs to one site (hosted installs)

**Who this affects:** installs in `host` tenancy mode. A single site and
`header` mode keep every account on the default tenant and behave as before.

**What changed:** `users.tenant_id` names the tenant an account belongs to.
An account signs in on its own site's host only (its session on any other
host, the main site's included, is signed out), a name or an address is
unique within a tenant (two sites may each have a `jeremy`), and a site's
people hold its roles through `user_tenant_role`. Network administrators stay
on the network: they are default tenant accounts and do not sign in on a site's
host. Triggers refuse a network role on a site account, a site role or
membership on another tenant's account, and an item, revision or comment whose
author belongs to another tenant (the anonymous account excepted).
`trovato import --site` now takes `user` records, `trovato site create` makes
`--owner` a new account on the site (with `--owner-mail`; set a password with
`trovato user reset-password --site <site> <user>`), and `trovato site member
add` finds the site's own accounts only.

**The migration** (`20261231002300_user_tenant`) moves every existing account:
an administrator, an account holding a network role, the anonymous account
and an account no site references stay on the default tenant; an account
referenced (membership, site role, an item, revision or comment it authored, a
file it owns) on exactly one site and nowhere on the default tenant moves to
that site; an account referenced on several tenants stays where it is an
operator or is referenced on the default tenant, else on the tenant with the
most references, and every other tenant gets a copy with a new id (the same
name, display name and address; no password, no session, no token, no
passkey) to which that tenant's references are repointed. The migration
prints the counts (`kept`, `moved`, `split`) as a notice. The two install wide
unique indexes on name and address are replaced by per tenant ones in the same
file; the previous release does not read the column, but its name and address lookups have no tenant condition and its site side writes are subject to the new triggers, so once two tenants hold the same name, or an account has moved or split, it can pick another tenant's account or have a write refused. Run the migration only as part of the upgrade, and do not roll back to the previous release afterwards.

**What you must do:** nothing for the upgrade. A person whose account was
split to a site sets a password there with the site's password reset, or you
run `trovato user reset-password --site <site> <user>`.

### New optional `ENCRYPTION_KEY`

**Who is affected:** a deployment that already sets `ENCRYPTION_KEY` for some
other purpose; for everyone else nothing changes until a later release adds a
feature that needs it (TOTP enrolment is the first). **Check before you
upgrade:** if `ENCRYPTION_KEY` is defined in your environment, even empty, make
it a valid value (64 hex characters or the base64 of 32 bytes) or remove it, or
the server will not start.

**What changed.** The kernel reads an optional `ENCRYPTION_KEY`: 32 random bytes
given as 64 hex characters or as base64 (`openssl rand -hex 32`). It is the
master key for secrets the kernel stores encrypted at rest; each use derives
its own key from it. Unset, nothing changes and those features stay off. Set
but empty or malformed, the server refuses to start and says so. Keep it with your
other secrets and back it up: a value sealed under it cannot be opened without
it, and changing it makes everything sealed so far unreadable. The upgrade also
adds the `user_totp` and `user_recovery_codes` tables; nothing reads them yet,
and sign in is unchanged.

### The tracing target is now `trovato::telemetry`

**Who is affected:** an operator whose `RUST_LOG` or `EnvFilter` directive, or
whose log or collector rule, names the old target (the old design name).
**Check before you upgrade:** search your configuration for that old target.

**What changed.** The kernel's telemetry spans use the tracing target
`trovato::telemetry` instead. Change `RUST_LOG=<old target>=trace` to
`RUST_LOG=trovato::telemetry=trace`, and any collector rule that matched the
old target the same way. A rule left on the old target matches nothing and
fails silently. See [docs/tracing.md](docs/tracing.md).

### Search takes `type` and `sort`; plugins get `search-items`

`/search` and `GET /api/v1/search` now read `type` (repeat it or give a comma
list) and `sort` (`relevance`, `newest`, `oldest`, `title`). Existing `q` and
paging URLs behave as before. Nothing to migrate.

A request that carries `type` or `sort` is answered by the server, never by the
in browser Pagefind index (which holds neither), so the filter form is on the
server results page; the pager keeps every parameter.

- **Sites with a custom `search.html`.** The kernel template now renders a
  filter form after the search box and builds its pager links from
  `pager_query`. A site template that is not updated keeps working, but shows no
  controls and its pager links drop `type` and `sort`. To offer them, render the
  new context values: `type_options` (`name`, `label`, `checked`),
  `sort_options` (`value`, `label`, `selected`), `filters_active`, `limit_param`
  (the page size when it is not the default, kept as a hidden field) and
  `pager_query` (every pair of the request except `page`; print it as
  `/search?{{ pager_query }}&page={{ next_page }}`). Copy the form from the
  kernel's `templates/search.html`; it is a GET form with a fieldset and
  legend, labelled controls and no script.
- **Plugin authors.** The new `search-items` call (`trovato_sdk::host::search_items`,
  `item-api` interface) runs the site search as the acting user with the access
  rules of `/search`, restricted by content type or by a list of item ids (at
  most 10,000; more is `ERR_ITEM_SEARCH_IDS_TOO_MANY`, -67). It is additive: a
  plugin that does not use it is unaffected.

### API tokens carry scopes; existing tokens become read only and expire within a year

What changed: every API token now has a grant, a set of scopes (`content:read`, `content:write`, `full`), an optional tool allowlist, an `apply` bit and an expiry of at most one year. A token reaches only what its user's permissions and its scopes both allow, and a token without `full` is never an administrator and is refused account management (`/api/tokens`, `/user/...`), every `/admin` page and `/oauth/authorize`; an allowlist holds at most 32 exact names or `<owner>_*` patterns. A token that is revoked, expired or whose owner is blocked is refused on its next request, and the MCP server no longer caches permissions for a session.

Who is affected: every site with API tokens or MCP clients. The migration (`20261231000700_api_token_scopes.sql`) gives each existing token `content:read`, no `apply`, no allowlist, and an expiry one year from the migration (an earlier expiry is kept; a token that never expired now does). A script that wrote, administered or managed tokens through a token breaks: its writes are refused, and `apply` is off.

How to find out: `SELECT name, user_id FROM api_tokens;` lists them. After the upgrade, issue a replacement at `/user/tokens` (or `POST /api/v1/tokens` from a `full` token or a browser session) with `{"name": "...", "scopes": ["content:write"], "apply": true, "expires_in_days": 90}`; use `full` only for a client that must administer the site or manage tokens. Rolling back to the previous release ignores the new columns, so a rolled back token acts as its whole user again.

### A Markdown text format, and ODT uploads

**Who is affected:** every site; nothing existing changes. **Check before
you upgrade:** nothing to look up.

**What changed.** A built in text format `markdown` is added, rendered by the
kernel's Markdown renderer and cleaned by its Markdown sanitizer, with the
permission `use markdown`. The upgrade grants that permission to every role
that holds `use filtered_html`, so those editors see Markdown in the format
selector; grant it to other roles on the permissions screen. A site that
already made its own format named `markdown` keeps that row but gets no grant for it; `markdown` is now a reserved built in name, so rename or recreate it. OpenDocument
text files (`.odt`) can be uploaded; HTML still cannot. Plugins that declare the
new `doc-convert` host interface can convert a stored DOCX, ODT, PDF or text
file to Markdown (see `docs/plugin-capabilities.md`); the optional site config
key `doc_convert` sets its limits.

### `/api/v1/batch` now refuses names nothing can run

**Who is affected:** anyone with a script or plugin that calls `POST /api/v1/batch`. Nobody else needs to act. **Check before you upgrade:**
search your scripts for `operation_type`; a value other than a content list bulk
action (`publish`, `unpublish`, `promote`, `demote`, `sticky`, `unsticky`,
`delete`, `move_to_stage`) is affected.

**What changed.** The endpoint used to store any `operation_type` and run
nothing, so a batch only recorded an intention. It now runs the content list's
bulk actions, and answers `400` for any other name, and `403` for a registered
name the caller may not run. `params.item_ids` (an array of item ids, at least
one) is required, and `move_to_stage` also takes `params.stage`. A selection of
up to 100 items has run when the call returns; a larger one runs in the
background, 100 items at a time, as the user who submitted it, and
`GET /api/v1/batch/{id}` shows its progress. The content list's bulk form uses the
same path, so a large selection no longer runs inside one request.

**No migration.** The kernel queue of batch jobs uses the existing
`plugin_queue` table under the reserved name `__kernel_batch`. Rolling back the
binary leaves any queued batch job unread.

### The largest upload is configurable

**Who is affected:** every site; nothing changes unless you act. **Check before
you upgrade:** nothing to look up. A site that sets nothing accepts 10 MiB per
file, exactly as before.

**What changed.** The 10 MiB limit was a constant. It is now the ceiling,
`UPLOAD_MAX_FILE_SIZE` (bytes, or a `KiB`, `MiB` or `GiB` suffix; default
`10MiB`), and the server refuses to start when it is above `1GiB` or is not a
size. Under it, an administrator can set lower limits on `/admin/config/media`:
site wide, per file type group and per role. No limit there can be above the
ceiling, and the forms say so. Config import holds a file to the ceiling only.

**Memory.** An upload is held in memory while it is read and checked. Raise
`UPLOAD_MAX_FILE_SIZE` only as far as concurrent uploads times the ceiling fit
in the memory of the process; `INSTALL.md` has the variable.

**`trovato import`.** A `file` record over the limit of its owner and type is
now refused on its own, the rest of the file is imported, and the command exits
nonzero. Before, no size was checked. `--skip-upload-limits` registers such a
file with a warning. A migration that brings in files over 10 MiB needs the
ceiling raised or that flag.

**No migration, no new table.** The limits are one `site_config` row,
`upload_limits`. Rolling back the binary leaves the row unread.

### Imported Drupal password hashes are accepted

**Who is affected:** anyone migrating a Drupal site's accounts with
`trovato import`. Nothing to do for a site that does not.

`trovato import` now accepts a `user` record whose `password_hash` is a
Drupal hash (`$2y$` bcrypt, `$S$` SHA 512, `$P$` or `$H$` MD5, or a `U$`
form from a Drupal 6 upgrade), up to a bcrypt cost of 16 or a portable
count of 2^20; a hash beyond that is refused. The account signs in with its old password,
and that first sign in replaces the stored hash with an Argon2id hash. No
migration; nothing else writes such a hash. Until an account signs in, its
stored hash is a weaker one than Argon2id, so treat the import file as
sensitive and remove it afterwards.

### Groups are per site: planned downtime

**Who is affected:** anyone who upgrades by rolling image replacement rather
than planned downtime, anyone running `TENANT_RESOLUTION_METHOD=host`, and
anyone with their own SQL that writes `group_type` with `ON CONFLICT
(machine_name)` or reads the group tables from a plugin on a site's host.
Apart from such SQL, nobody running a single server with brief downtime at
each release needs to act; that SQL must be changed (below) whatever the
downtime.

**What changed.** Hosted tenancy part 7
([docs/design/hosted-tenancy.md](docs/design/hosted-tenancy.md)) makes
groups per site. `20261231000100_incompatible_groups_per_tenant.sql` adds
`tenant_id` to `group_type` (NULL, a network type every site sees, for every
existing row) and replaces its `machine_name` primary key with two partial
unique indexes, `(machine_name) WHERE tenant_id IS NULL` and `(tenant_id,
machine_name) WHERE tenant_id IS NOT NULL`. The previous release's group
type save names the old key as its `ON CONFLICT` arbiter, so it would fail
against the new schema; the migration is therefore named `_incompatible_`,
and older binaries refuse to start against it. It also adds `tenant_id` to
`group_relationship` (each existing row takes its group item's site, so on a
single site every row stays on the default tenant), removes any stored link
of a group to an item on another site (the item stays, outside the group),
adds a trigger refusing a relationship not on its group's site or a grouped
item not on it, and adds an index on `(tenant_id, target_id, group_id)` for
memberships. On a single site groups
behave exactly as before. In `host` mode a plugin's own SQL over
`group_type`, `group_relationship`, `group_stats` or `group_membership_role`
is refused on a site's host, so the `trovato_groups` directory, a group's
content tab and its counts show nothing there for now.

**What to do.** Take the site offline (or drain to maintenance mode) before
running `trovato migrate`, replace every server with this release's binary,
then bring it back. Rolling back after the migration means restoring from
backup, as with any `_incompatible_` migration. Change your own SQL that
writes `group_type` with `ON CONFLICT (machine_name)` to name
`(machine_name) WHERE tenant_id IS NULL`.

### Signed in users and members see at least what anonymous visitors see in a group (behavior change)

**Behavior change.** **Who is affected:** a site with a group type that is not
private and has an outsider role mapped from `anonymous user`.

**What changed.** Before, an outsider role mapped from `anonymous user`
reached only the anonymous visitor: a signed in user holds `authenticated user`
instead, and an active member holds only insider and individual roles. So a
public group the anonymous visitor could see answered 404 to a signed in person
who was not in it, and to a member whose site roles mapped no insider role. Now
what such a role grants is a floor every viewer holds in that type, signed in
or not, member, pending, invited or not a member, on the item page and in every
listing, search and Gather included. Private types are unchanged: outsiders get
nothing there.

**What to do.** Nothing, unless the site relied on the old behaviour to hide a
group from signed in users while showing it to anonymous visitors. Such a type
must be made private (`visibility` set to `private` at
`/admin/structure/group-types`); its members then see it through their insider
and individual roles.

**How to find out.** For each group type that is not private, look for an
outsider role whose site roles include `anonymous user`. Every permission it
grants is now granted to every viewer of that type's groups.

### `tap_field_access` input gains an optional `item` block; field decisions carry group roles

**Who is affected:** a plugin that implements `tap_field_access`, and a site
that enables one. Nobody else.

**What changed.** The `tap_field_access` input has a new optional field,
`item`, present when the decision is about a real item: `{ groups: [{ group_id,
group_type, relation, member, roles }] }`, the groups holding the item and the
viewer's roles in each. It is skipped when absent and has a serde default, so a
plugin built before it parses the input unchanged, and no existing field moved.
The stock `trovato_field_access_ref` plugin adds `group_role_rules` to its
`field_rules` (`{ "<item_type>": { "<field>": ["<group_type>/<role>"] } }`);
existing rules are unchanged.

The field access decision cache key now holds a hash of that block, so two
items whose groups or viewer roles differ never share an entry. Every key
changes: the cache is in memory, so nothing is migrated, and the first reads
after the upgrade each ask the plugins once.

**What to do.** Nothing. A plugin that wants per group tiers reads `item`.
Rebuild a plugin against the new SDK to get the typed `FieldAccessItem`.

**How to find out.** `git grep tap_field_access` in your plugins.

### Geocoding through a plugin: the `geo.geocode` slot, `geocode_cache`, `GEOCODE_CACHE_DAYS`

**What changed.** A plugin can now turn an address into coordinates through the
`geo.geocode` provider slot and the new `geo` host interface. One migration adds
the `geocode_cache` table (expand only: nothing reads it but the new service, so
the previous release ignores it and a rollback leaves it in place). Two settings
are new and both optional: `SLOT_GEO_GEOCODE` (`builtin` by default) and
`GEOCODE_CACHE_DAYS` (30).

**Who it affects.** Nobody, unless you choose a provider: with the default the
slot answers "not available", nothing is cached and no address leaves the site.
A site that sets `SLOT_GEO_GEOCODE=plugin:trovato_geo_nominatim` (or another
provider) sends the addresses its plugins ask about to that vendor, which is a
privacy decision to take first (see [docs/deployment/geocoding.md](docs/deployment/geocoding.md)),
and must set the plugin's `contact_email` variable for the public Nominatim.

**What to check first.** Nothing is required. A plugin you wrote that already
declares a host interface named `geo` is not affected either (the name was
refused before this release). To use it: enable the provider plugin, set
`SLOT_GEO_GEOCODE`, restart. A chosen plugin that is missing, disabled or does
not offer the slot stops the server at startup, naming it.

### A new plugin, `trovato_doc_ingest`, and the `administer doc ingest` permission

What changed: the plugin converts a document attached to an item (DOCX, ODT, PDF with a text layer) into Markdown in a long text field of the same item. It is off by default and its migration adds two tables of its own, `doc_ingest_mapping` and `doc_ingest_status`; no kernel table changes.

Who is affected: only a site that enables it. Enabling it registers the permission `administer doc ingest`, held by no role until you grant it (administrators hold it already). The admin page is at `/admin/config/content/doc-ingest`. See [Document ingest](docs/doc-ingest.md).

How to find out: nothing to check first. Rolling back to the previous release leaves the two tables unused.

### Shared page cache (B313): nothing changes until `PAGE_CACHE_TTL` is set

**Who is affected:** only a deployment that sets `PAGE_CACHE_TTL`.

**What changed.** The kernel can keep the HTML of an anonymous page it already
judges safe to share (the B303 rule) in Redis and serve it to every server
until a recorded write or the time to live ends it. It is off, and costs a
branch per request, until `PAGE_CACHE_TTL` is set above 0 (seconds, at most
86400). See the "Page cache" section of `docs/deployment/cdn.md` for what is
cached, the one second staleness bound, and sizing Redis.

**How to find out.** `grep PAGE_CACHE_TTL` your environment; unset is off.

### Votes: new tables, nothing to do

Votes add four tables (`vote_kind`, `vote`, `vote_aggregate`,
`vote_reaction_count`), four functions (`vote_recompute`, `vote_purge_target`,
`vote_purge_user_votes`, `vote_purge_user`) and three delete triggers (on `item`,
`comment` and `users`) that remove a deleted target's or user's votes. The
migration only adds; the previous release ignores all of it, so a rollback needs
nothing. No site has a vote kind until one is imported, so nothing changes for
anyone who does nothing. A plugin may now export `tap_vote`. See
[docs/votes.md](docs/votes.md).

### Unique fields: a new table and a trigger, nothing to do

A field definition may now say `"constraints": {"unique": true}` (on `Text`,
`Email`, `Integer`, `Link`, `Telephone` and `Date`; a `Text` field may say
`{"case_insensitive": true}`), and no two items of the type on one site may
then hold one value. The migration adds the `item_unique` table and a trigger
on `item_type` and `site_item_type`; the previous release never reads the
table. No field is unique until one is set, and while none is, a rollback
needs nothing. Once one is, the previous release writes items without
claiming their values: before rolling back, turn `unique` off on every field
(which deletes its claims), and turn it on again after upgrading once more,
when the backfill allows it on a field with values (until then, only on a
field with none). Until the backfill lands, `unique` is refused on a
field that already holds values: a config import, or a plugin declaration,
that turns it on for such a field fails with a message saying so. See
[docs/design/Design-Content-Model.md](docs/design/Design-Content-Model.md#unique-fields).

### The item reference index: a new table; run `trovato references rebuild` once

The migration adds `item_reference`, one row per item that references
another item (from `RecordReference` fields in this release), written by
every item save. The table is created empty: after upgrading, run once

```
trovato references rebuild
```

to write the rows of the items already stored. It runs online, a thousand
items per transaction, and can be run again at any time; nothing reads the
index yet, so until it has run nothing behaves differently. The previous
release never reads the table, so a rollback needs nothing; it does not
write the table either, so after upgrading again, run the rebuild again.
See [docs/cli-reference.md](docs/cli-reference.md#trovato-references-rebuild).

### Passkeys record their RP ID; `WEBAUTHN_RP_ID` and `WEBAUTHN_RELATED_ORIGINS`

**Who is affected:** every site; it matters only to one that changes its
domain. **What changed:** `webauthn_credentials` gains `rp_id TEXT NOT NULL
DEFAULT ''`. The first start of the new release fills it, for every existing
passkey, with the RP ID the running configuration gives (the host of `SITE_URL`,
or `WEBAUTHN_RP_ID`); the migration cannot, because only the configuration
knows it. The previous release keeps working against the new column (it inserts
the default), so a rollback is safe. Upgrade **before** you change `SITE_URL`,
or the backfill records the new host for passkeys made under the old one.
Two optional variables are new: `WEBAUTHN_RP_ID` (default: the host of
`SITE_URL`, as before) and `WEBAUTHN_RELATED_ORIGINS` (comma separated
`https://` origins, default none). The server refuses to start, naming the
variable, for an RP ID that is an IP address or neither the `SITE_URL` host nor
a parent of it (unless related origins are set), or a related origin that is not
`https://`. With neither set nothing changes, and `GET /.well-known/webauthn`
answers 404. **Check before a move:** `trovato domain check --site-url <new>`;
see [changing the domain](docs/operations/changing-domain.md).

### Uploaded images lose their metadata by default (behavior change)

**Behavior change.** **Who is affected:** every site that accepts image uploads
(editors, plugin upload routes, config import). **Check before you upgrade:**
nothing to look up; the default changes what is stored.

**What changed.** Every JPEG, PNG, GIF and WebP stored through the file service
now has its EXIF, GPS, XMP, IPTC, comment and text metadata removed, without
re-encoding a pixel. The color profile, the rotation of a photo (as a minimal
EXIF holding only Orientation) and the looping of an animated GIF are kept. So
the bytes of an uploaded image, and its `file_managed.filesize`, differ from the
upload's. A malformed image is refused with a 415 rather than stored unstripped.
Image style derivatives never carry metadata, and are now rotated upright by the
photo's EXIF orientation before the effects run, so a portrait phone photo is no
longer served sideways.

**What to do.** Nothing, to get the new default. To keep metadata, open
`/admin/config/media` ("Files and uploads") and choose "Always keep it". Leave
"Keep the location too" off to remove only the GPS position, the IPTC location
fields and the XMP packet; turn it on to store files exactly as uploaded. The
settings are the `site_config` keys `file_metadata_policy` (`strip`, the default
when absent; `uploader_choice`, which for now behaves as `strip`; `keep`) and
`file_metadata_keep_location` (a boolean, default false). Files already stored
are not changed.

**Cached derivatives.** The derivative cache key is unchanged, so a derivative
of a rotated photo that was generated before this release stays as it is until
it is regenerated. To regenerate them all, delete the cache tree, which holds
nothing but derivatives, and the image style route rebuilds each on its next
request: `rm -r "${UPLOADS_DIR:?}/styles"` with `UPLOADS_DIR` set to the directory the server uses (the command refuses to run when it is empty), or remove the `styles/`
prefix of the bucket on S3.

### The unused Gather relationship handler is removed (internal)

**Who is affected:** nobody. `RelationshipHandler`, `RelationshipContext`,
`JoinSpec` and the registry methods that held them were a Rust extension point
that no kernel code ever called and a WASM plugin cannot implement. A plugin
manifest that declares a Gather relationship still parses and still gets the
"unknown handler" warning it always got. Nothing to do.

### No default cron key (behavior change)

**Behavior change.** **Who is affected:** a site that calls `POST /cron/default-cron-key`, either because it never set `CRON_KEY` (the kernel then used that value) or because it copied `.env.example`, which shipped it.

**What changed.** `CRON_KEY` has no default. Unset, empty, or the literal `default-cron-key`, HTTP cron is disabled: `POST /cron/{key}` answers 403 "HTTP cron is disabled on this site: set CRON_KEY" for every key, and startup logs a warning when the built-in scheduler is off too. The old default let anyone who read the example file trigger cron, plugin AI spend and index rebuilds included.

**Do this before you upgrade, if an outside caller runs cron.** Set a key and use it in the caller's URL: `openssl rand -hex 32`, then `CRON_KEY=<that value>` in the environment. Or drop the outside caller and let the built-in scheduler run cron, which needs no key (`CRON_INTERVAL_SECS`, or the setting on `/admin/reports/cron`).

**To find out whether this is you:** `grep -rn "cron/default-cron-key"` over your crontabs, systemd timers and sidecar definitions, and check that `CRON_KEY` is set in the running environment.

### Text messages: the `message.send` slot

Nothing changes unless `SLOT_MESSAGE_SEND` is set: with it unset or `builtin`, no
message is queued or sent, no message worker starts, and every send (the new
`trovato message send` command, or a plugin's `message-send`) is refused with "no
message provider configured".

What is new, all additive: one new tap, `tap_slot_message_send`, which the kernel
calls only on a plugin the operator chose; a new host interface, `message`, a
plugin must declare; six new error codes (-120 to -125); a new table,
`message_outbox`, that the previous release neither reads nor writes (so a
rollback is safe); the settings `MESSAGE_DAILY_LIMIT` (200), `MESSAGE_RECIPIENT_HOURLY_LIMIT`
(5), `MESSAGE_SENDER` and `MESSAGE_MAX_ATTEMPTS`; and the `trovato_message_twilio`
plugin, disabled by default.

Who is affected: only a site that chooses a plugin for the slot, under the rules of
the mail slot (the server refuses to start if the plugin is missing or does not fit,
and it cannot be disabled until the setting is changed). The recipient's number and
the message go to the vendor chosen. See [docs/deployment/message-slot.md](docs/deployment/message-slot.md)

### Machine translation prefill for editors

Nothing changes for a site with no AI provider configured: the translation form
looks and saves exactly as before. With one configured (a chat provider,
enabled), editors who hold both `translate content` and `use ai` now see a
"Prefill with machine translation" button on the translation form. It sends the
item's title and its `Text` and `TextLong` fields, as that editor may see them,
to the AI provider, fills the form's boxes with the answer and saves nothing;
the editor reviews the draft and presses Save translation. The call counts
against the editor's AI token budget (usage source `translate`).

Item text leaves the site for the AI provider, or for the plugin's vendor when
`SLOT_TEXT_TRANSLATE=plugin:<machine name>` names one. Leave the setting unset
for the AI provider, and remove the `use ai` permission from roles that should
not send item text out. With a plugin chosen, `use ai` does not apply: remove
`translate content` instead.

What is new, all additive: the `text.translate` slot (`SLOT_TEXT_TRANSLATE`,
default `builtin`), its tap `tap_slot_text_translate`, and a `machine_draft`
column on `item_translation` (a `NOT NULL DEFAULT FALSE` column added by
`trovato_content_translation`'s second migration; the previous release neither
reads nor writes it, so a rollback is safe). A translation saved from a machine
draft is marked, and the translation screen says so. A saved `TextLong`
translation now keeps its original's text format, so its filter runs when the
translation is shown, as it does for an edit. See
[docs/deployment/text-translate-slot.md](docs/deployment/text-translate-slot.md)
and [docs/design/slots.md](docs/design/slots.md).

### Field kinds a plugin declares

**Who is affected:** plugin authors; operators who enable a plugin that declares
field kinds. **Check before you upgrade:** nothing changes for a site that
enables no plugin declaring kinds.

**What changed.** One additive `FieldType` variant, `FieldType::Plugin { kind }`,
and three additive taps: `tap_field_kinds` (a plugin declares kinds of field as
data: named parts, each one of the kernel's inputs), and the optional
`tap_field_validate` and `tap_field_render`. The kernel builds the form, stores,
checks and shows such a field itself. `FieldType` is `#[non_exhaustive]`, so a
plugin that matches on it already needs a `_` arm. See "Field kinds a plugin
declares" in `docs/plugin-development.md`.

**What to know if you use one.** Disabling or removing a plugin whose kinds a
content type uses never breaks an item: the page still renders (the stored parts
as escaped text), and a save that leaves the field untouched succeeds. A write
that changes the field, and a config or `trovato import` of a type or item using
the kind, is refused with a message naming the kind and its plugin until the
plugin is enabled again. Enabling or disabling takes effect when the server
restarts.

### Moderation states and transitions are site configuration (B301)

**Who is affected:** nobody who keeps the three states Draft, Published and
Archived. A site that wants another state or transition.

**What changed.** The states and transitions a moderated content type's items
move through used to be three compiled-in constants and a database check
constraint; they are now one site configuration variable,
`moderation.workflows`, parsed into a typed workflow a type names in its
settings (`moderation_workflow`, defaulting to the shipped `editorial`
workflow). The migration drops the check constraint and seeds the variable
with exactly the old three states and five transitions under their old
permission names (`use editorial transition publish`, and so on), so an
existing site's roles, items and revisions are unaffected: nothing to do.
One behaviour change: a save that asks for a stage move together with a draft
over a published item used to be accepted with the move silently dropped; it is
now refused with a message to save the move separately.

See [docs/design/moderation-workflows.md](docs/design/moderation-workflows.md).

To add a workflow, write a `variable.moderation_workflows.yml` naming
`moderation.workflows` with the existing workflows plus the new one (`config
export` gives you the existing ones), and a content type's YAML names it in
`settings.moderation_workflow`; `config import` validates both. A
transition's permission is derived the same way a stored text format's `use
<format>` permission is, so it shows up on the permission grid and in a role
file's accepted permissions as soon as the workflow is imported.

**How to find out.** Nothing to grep for on a site that only uses
`editorial`; `config export` on a site that already has a custom
`moderation.workflows` value shows what it has.

### A 404 log, item cloning, and a per type "has its own page" setting (B306)

**Who is affected:** nobody who does not use any of the three. No action
needed to keep a site answering exactly as it did before.

**What changed.**

A new table, `not_found_log`, records the addresses a visitor requested with a
`GET` or `HEAD` that the site could not find, aggregated per site, path and
language (system paths and the ignore list below are skipped, and a hit is
dropped rather than waited for when the write queue is full). It is on by
default, keeps 90 days or 10,000 rows (whichever is smaller), and ignores a
short list of paths common to a scan for another CMS's files
(`wp-admin`, `wp-login`, `wp-content`, `wp-includes`, `xmlrpc`, `.php`, `.asp`,
`.env`, `.git`, `cgi-bin`) out of the box. Turn it off, or change its
retention, row cap or ignore list, at
`/admin/reports/page-not-found/settings` (`administer site`). It stores no IP
address, user id, user agent or query string.

A new permission, `clone {type} content`, is added for every content type a
site already has, granted to no role (an administrator and `administer
content` already hold it implicitly, so nothing changes for them). Grant it
to a role whose members should be able to clone an item of that type into a
draft.

Every content type gains a settings key, `has_page`, defaulting to on for
every type that exists today, so no site changes behavior until an
administrator turns one off on purpose at a type's edit screen. Off, an item
of that type answers 404 at its own address to an ordinary visitor, is left
out of the sitemap, and is left out of both search backends; it still appears
anywhere it is embedded, referenced or listed.

**How to find out.** Nothing to grep for; every default keeps today's
behavior. See [docs/admin-permissions.md](docs/admin-permissions.md) for the
new routes and permission.

### `style-src` no longer allows `'unsafe-inline'` (BL-68)

**Who is affected:** a theme or a plugin whose templates, or whose JavaScript,
render a `style="..."` attribute or a `<style>` element.

**What changed.** The default Content-Security-Policy's `style-src` directive
dropped `'unsafe-inline'`, the same way `script-src` already carried none. A
browser enforcing the policy now ignores any `style` attribute and any
`<style>` element wherever it appears — a stock template, a theme's template,
or markup a plugin's JavaScript inserts — rather than running it. Nothing
refuses to load and nothing errors: the element or attribute that carried the
style renders without it, visually degraded, exactly as an inline script
already degrades under `script-src` (BL-08). The stock templates, the stock
JavaScript, and the installer, fallback-error and group pages that render outside the
theme engine carry no `style=` of their own any more, their declarations
having moved to the stylesheet for their area, a `data-*` attribute plus a
stylesheet rule, or a CSSOM assignment (`el.style.foo = ...`, which this
directive does not touch) from a script file.

**How to find out.** `grep -rn 'style=' plugins/*/templates plugins/*/static/js`
(or the equivalent for an out-of-tree theme) finds every attribute that would
now be ignored; `grep -rln '<style' plugins/*/templates` finds a `<style>`
element the same way. Run the site with `CSP_REPORT_ONLY=true` and watch the
browser console, or a configured `CSP_REPORT_URI`, for a `style-src` violation
naming the file to fix.

### `DATA_DIR`

**Who this affects:** only a site that sets the new `DATA_DIR`. Nothing moves
without it: with `DATA_DIR` unset, uploads and the search index stay where
they are today. A site that sets it must move its existing `uploads` and
`static/pagefind` directories under `$DATA_DIR` first (as `uploads` and
`pagefind`), or set `UPLOADS_DIR` and `PAGEFIND_OUTPUT_DIR` to the old places.
See [read only root](docs/deployment/read-only-root.md).

### The unversioned `/api/...` paths are gone, and the stage routes call tools

**Who this affects:** any client that still calls a kernel JSON route at its
old unversioned path (`/api/items`, `/api/item/{id}`, `/api/comment/{id}`,
`/api/category`, `/api/tag`, `/api/tokens`, `/api/batch`, `/api/search`,
`/api/query/{id}`, `/api/block-editor/...`, `/api/ai/assist`,
`/api/openapi.json` and the rest of the deprecated aliases), and any client of
the stage routes under `/api/v1/stages`.

**What changed:**

- Every deprecated alias answered `Deprecation: true` since the `/api/v1`
  prefix arrived. They now answer 404. Use the same path under `/api/v1`.
- `GET /api/v1/stages`, `GET /api/v1/stages/{id}/review`,
  `POST /api/v1/stages/{id}/publish` and `POST /api/v1/stages/{id}/discard` are
  adapters over the tools `stage_list`, `stage_review`, `stage_publish` and
  `stage_discard`. The paths are unchanged; the answers differ:
  - the list is `{data, total, page, per_page}`, not a bare array;
  - a stale publish is `409` with `{error: "conflict", message, detail}`, the
    fresh review under `detail` (it was `{error: "stale_review", message,
    review}`);
  - a refused request (a bad entity key) is `422` with the field error shape
    (it was `400`);
  - `preview` in a discard body must be `true` or `false`; any other value is
    `400` and nothing is discarded;
  - `discard` with `preview: true` answers the tool's description
    (`{summary, details}`), not the bare preview;
  - a publish or discard by an API token that does not hold the `apply` grant
    is stored as a proposal and answers `202`; a browser session and a token
    with `apply` still run it directly.
- `/api/v1/openapi.json` now takes the request and response schemas of a route
  that is an adapter from the tool registry (`x-tool`, `x-effect`).

**To find out before upgrading** whether a client is affected, look in the web
server's access log for `/api/` paths that do not start with `/api/v1/`; the
responses to them already carry the `Deprecation` header.

### A plugin exposes an operation as a tool, and `tap_api` is gone

**Who this affects:** every plugin that implements `tap_api` or
`tap_assistant_tool`, uses `MenuRoute::api`, or builds an `AssistantTool`, and
every client of a plugin's JSON route. A site that runs only the plugins in this
repository needs nothing: they are migrated.

**What changed, and the replacement for each:**

- The tap `tap_api` is removed from the SDK, the WIT and the dispatcher. A
  page for a browser (HTML, a form, a redirect, a download) is a plugin page
  route: declare it with `MenuRoute::route(method, path, callback)` (what
  `MenuRoute::api` was, with `handler_type = "route"`) and answer it in the new
  tap `tap_page`, whose input and output are the unchanged `ApiRequest` and
  `ApiResponse`. List `tap_page` in `[taps] implements` instead of `tap_api`.
- A route that served JSON is a tool. Declare it in the new tap `tap_tools`
  (`ToolDeclaration`) and answer it in the new tap `tap_tool` (`ToolRequest`,
  `ToolResponse`). It is then on `GET /api/v1/tools`, `POST /api/v1/tools/{name}`,
  MCP and the AI Assistant, through one invoker. Its old path is gone; the
  tool name is `<plugin>_<action>`.
- A menu entry with `handler_type = "api"` is dropped at startup, with the
  reason shown on `/admin/plugins` (the site still boots). Use
  `handler_type = "route"` for a page, a tool for JSON.
- `tap_assistant_tool` is removed, with the types `AssistantTool`,
  `AssistantToolKind`, `AssistantToolMode`, `AssistantToolCall`,
  `AssistantToolResult` and `AssistantRisk`, and `RegisteredScope::tool` and
  `write_tool_count`. `AssistantScope::tools` is now a list of registered tool
  names (`AssistantScope::tool(name)` and `tools([...])` take names); a scope
  naming an unknown tool is dropped at boot with a reason. Declare each tool in
  `tap_tools`, with its effect (`read`, `write` or `destructive`) in place of
  the old kind and risk: a write becomes a proposal on the Assistant as before,
  and a `destructive` tool is high risk on the card.
- `AssistantRegistry::from_tap_results` and `register` take a second argument,
  the check that a tool name is registered, for a plugin workspace that
  validates its own scopes.
- Over the JSON API a plugin's write is now a tool call: a person in a browser
  session or a token holding the `apply` grant runs it directly; any other
  caller gets a proposal (`202`). The legacy `error` key the old plugin routes
  added to their error bodies is not on the tools surface.
- The plugin API version is unchanged (`0.107`, not yet released); a plugin
  built for `0.107` before this change must be rebuilt.

**To find out before upgrading** whether a plugin is affected, search its source
for `tap_api`, `tap_assistant_tool`, `MenuRoute::api` and `AssistantTool`, and
its `.info.toml` for `tap_api` or `tap_assistant_tool` in `implements`. A
plugin whose manifest still lists a removed tap fails to load with an unknown
tap error.

### Plugin authors: `visible-items`, and a series and a book that follow access

**Who this affects:** plugin authors who list items with `query-raw`, and sites
running `trovato_series` or `trovato_book`.

**What changed:** a new `item-api` host call, `visible-items`
(`host::visible_items(ids, operation)` in the SDK), returns the ids of a list
the current viewer may perform an operation on, in the order given. It is
additive; no existing call changed. `trovato_series` and `trovato_book` now
filter what they list through it, so a part of a series or a page of a book the
viewer may not open (private group, unpublished, Internal stage) is no longer
linked, titled or counted for them. Both plugins declare `item-api` in their
manifests now.

**Do:** a plugin of your own that renders titles, links or counts of items it
found with `query-raw` should pass the ids through `host::visible_items(&ids,
"view")` first; see [plugin-capabilities.md](docs/plugin-capabilities.md#raw_sql).
Nothing is needed for an operator.

### Moving to a new domain: `SITE_URL_ALIASES` and `trovato domain rewrite-links`

Nothing changes unless you set `SITE_URL_ALIASES`, which is empty by default, so
no request is redirected. If you move a site to a new domain, set it to the old
host name; the old host then answers `301` to the new one (health probes, ACME
challenges and `/.well-known/webauthn` excepted). Startup refuses an alias that
is the `SITE_URL` host. Stored links, and the sender address (`SMTP_FROM_EMAIL`
and `site_mail`), are moved by hand: see
[changing the domain](docs/operations/changing-domain.md). To find out whether
this concerns you: whether `SITE_URL` is changing.

## v0.106.0 — 2026-12-06

### A plugin's plain `Grant` no longer opens an unpublished item (behavior change)

**Behavior change.** **Who is affected:** a site running a plugin whose
`tap_item_access` returns `Grant` for an item that is not published (a draft,
an archived item) and relies on that grant to show, edit or delete it.

**What changed.** A plain `AccessResult::Grant` now counts only on a published
item (`status = 1`). On any other item the kernel treats it as `Neutral`, so a
rule written about a type or an audience never opens drafts by accident. A new
variant, `AccessResult::GrantUnpublished`, grants whatever the item's status.
`Deny` still wins over both. The stock `trovato_blog` and `trovato_media`
plugins now return `GrantUnpublished` for the signed in author's own items, so
an author still sees and edits their own drafts.

**What to do.** A plugin that means to open unpublished items must return
`AccessResult::GrantUnpublished` there, built against this release's
`trovato-sdk`. Nothing else in the contract changed: the access input gains
two fields with defaults, `status` and `fields` (the item fields a plugin
declares in a new optional `[access]` table of its manifest, for example
`[access] fields = { trip = ["field_audience"] }`), so a plugin built against
the previous SDK still loads and still reads its input. A plugin that
declares fields for a type is the judge of that type: a failed call to it
about such an item (an input over the 8 MiB limit, a trap) counts as its
`Deny`. A `GrantUnpublished` returned from `tap_comment_access` counts as
`Neutral`; a comment plugin grants with `Grant` as before.

**How to find out.** Search your plugins for `AccessResult::Grant` in
`tap_item_access` and ask, for each, whether the item can be unpublished at
that point. After the upgrade, a page that showed a draft through a plugin and
now answers 404 is one.

### No write grants to a visitor with no session (behavior change)

**Behavior change.** **Who is affected:** a site whose plugin answers
`tap_item_access` with `Grant` for `edit`, `delete` or another operation that
is not `view` to a visitor who is not signed in, or whose anonymous role holds
an "own" permission such as `edit own content` or `delete own {type}`.

**What changed.** The anonymous visitor's id is the nil UUID, and every item
written by config import carries the nil UUID as its author. A plugin rule of
the natural form "an author may edit their own item" therefore matched every
anonymous visitor on every imported item, and the kernel honoured it: an
anonymous `POST /item/{id}/edit` saved. Now a plugin's `Grant` of any operation
but `view` to a user who is not signed in counts as `Neutral`, and the kernel
logs a warning naming the plugin, once per plugin and operation. The "own"
permissions (`{op} own content`, `{op} own {type}`) apply to a signed in user
only: the anonymous visitor is nobody's author. A plugin's `Grant` of `view`,
its `Deny`, and every grant to a signed in user are unchanged. Of the stock
plugins, `trovato_blog` grants its author rule for every operation, so an
anonymous visitor no longer edits or deletes a nil authored blog post through
it.

**If you do want anonymous editing,** grant the `anonymous user` role a
permission for any author's items, such as `edit {type} content` (the
per-type permission a plugin declares with `crud_for_type`, `edit blog content`
for the `blog` type) or `edit any content`; those still work, and they are
visible on the permissions page where a plugin's grant was not. The same
goes for `delete {type} content` and `delete any content` through the item
API (`POST /item/{id}/delete` with the `X-CSRF-Token` header); the delete
confirmation page asks a visitor to sign in first, as it did before.

**How to find out.** Look for `tap_item_access granted an operation other than
view to a visitor who is not signed in` in the log after the upgrade, and for
"own" permissions on the `anonymous user` role at `/admin/people/permissions`.

### Provider slots, and the mail transport as the first

Nothing changes unless `SLOT_MAIL_TRANSPORT` (or `SLOT_MAIL_TRANSPORT_BULK`) is
set: with neither, mail goes through SMTP exactly as before, and the SMTP path is
untouched.

What is new, all additive: one new tap, `tap_slot_mail_transport`, which the
kernel calls only on a plugin the operator chose; an optional `[slots]` section
in a plugin manifest (`provides = ["mail.transport"]`); a nullable
`mail_outbox.sent_via` column recording which provider accepted a message (the
previous release neither reads nor writes it, so a rollback is safe); and the
`trovato_mail_postmark` plugin, disabled by default.

Who is affected: only a site that chooses a plugin for the slot. Once it does,
the server refuses to start if that plugin is not installed, not enabled, does not
offer the slot or does not implement its tap, and the plugin cannot be disabled
until the setting is changed. See [docs/deployment/mail-slot.md](docs/deployment/mail-slot.md)
and [docs/design/slots.md](docs/design/slots.md).

### MCP and API token writes now return a proposal a person applies

**Affects** anyone whose agent or script writes through MCP (`item_create`,
`item_update`, `item_delete`, `stage_publish`, `stage_discard`) or through
`POST /api/v1/tools/{name}` with an API token. **Check first**: the
`tool_invocation` report (`/admin/reports/tools`, channel `mcp` or `api`,
effect `write` or `destructive`) lists what your agents write today.

Before, those calls changed the site at once. Now the invoker applies one write
policy to every surface. A `read` runs. A `write` or `destructive` call runs at
once only for a person in a browser session (cookie plus CSRF token), or an API
token holding the `apply` grant, which arrives with token scopes and which no
token holds yet. Every other call, always including MCP and the AI Assistant,
stores a proposal and changes nothing. The JSON API answers `202 Accepted` and
MCP answers `structuredContent`, both
`{ "proposal_id", "summary", "effect", "review_url" }`. A client that checked
for the tool's own output shape sees this one instead. On MCP, `tools/list` now
advertises that receipt as the `outputSchema` of every write and destructive
tool, and marks none of them idempotent, since each call stores a new
proposal, so a client that validates `structuredContent` keeps working; one that
read the old output schema to parse a created item must ask `proposal_get`, and
then `item_get`, once a person has applied it.

A person applies the change at `/admin/proposals` (they need `apply proposals`,
or it is a proposal they made themselves). Applying runs the tool again as that
person, so they need the tool's own permission and the item must still be
there. A proposal left alone expires after seven days
(`tools.proposal_expiry_days` in site config). An agent can ask whether its
proposal was applied with the read tool `proposal_get`.

`apply proposals` is a new permission, granted to no role by any migration; an
administrator holds it implicitly. A new nav link, Proposals, appears under
Reports for holders.

**The Assistant's proposals moved.** `ai_proposal` rows were copied into the new
`tool_proposal` table by migration `20261225000100`: `discarded` and `failed`
both become `rejected`, and a failed one keeps its message as the outcome. Open
proposals get seven days from their creation. `ai_proposal` stays in place for
this release and nothing writes to it; a later release drops it, which a
rollback to the previous release can therefore still read. A decision on a
copied proposal is written to its `ai_proposal` row too, so after a rollback the
previous release does not offer to apply it again, and a proposal the previous
release decided during a rolling upgrade is closed here as well.

The Assistant's JSON changed shape in two places: the conversation
(`GET /api/v1/assistant/{id}`) and the Apply and Discard responses
(`POST /api/v1/assistant/{id}/proposals/{proposal}/apply` and `.../discard`,
whose `proposal`). Both now give each proposal in the `tool_proposal` shape
(`state`, `summary`, `outcome`, `input`, with `rejected` where `discarded`
was) instead of `status`, `description`, `result`, `arguments`. A client of
either endpoint reads the new names. An Apply that a plugin refuses leaves
the proposal open, with the reason as its outcome, instead of ending it as
`failed`. A high risk Assistant proposal now needs a confirmation to apply,
as on `/admin/proposals`: the card's checkbox (posted as
`confirm=<proposal id>`) or `?confirm=1`; without it the Apply answers 400 and
the proposal stays open. Applying, from the card or the review page, also
checks again that the person may still use the Assistant scope.

What a requester reads as a proposal's outcome (`proposal_get`, the review
page) is the ids the write produced or touched, such as `{"id": "..."}`, not
the tool's output: that output was read with the access of the person who
applied it. Read the item yourself with `item_get`.

### Search statistics are counted per site: planned downtime

**Who is affected:** anyone who upgrades by rolling image replacement rather
than planned downtime, anyone running `TENANT_RESOLUTION_METHOD=host`, and
anyone with their own SQL that writes `search_query_daily` or `search_daily`
with `ON CONFLICT`. Nobody running a single server with brief downtime at each
release needs to act.

**What changed.** Hosted tenancy part 6
([docs/design/hosted-tenancy.md](docs/design/hosted-tenancy.md)) makes search
per site.
`20261228000100_incompatible_search_analytics_per_tenant.sql` adds `tenant_id`
to `search_query_daily` and `search_daily` (existing rows on the default
tenant) and widens their primary keys to `(tenant_id, day, query)` and
`(tenant_id, day)`. The previous release's analytics flush names the old keys
as its `ON CONFLICT` arbiters, so it would fail against the new schema; the
migration is therefore named `_incompatible_`, and older binaries refuse to
start against it. `20261228000101_ai_conversation_tenant.sql`,
`20261228000102_item_embeddings_tenant.sql` (only where pgvector is installed;
existing embeddings take their item's site) and
`20261228000103_tool_proposal_tenant.sql` add `tenant_id` to
`ai_conversation`, `item_embeddings` and `tool_proposal`, all compatible with
the previous release. `20261228000104_tool_proposal_tenant_index.sql` builds
an index on `tool_proposal (tenant_id, created)` concurrently, and
`20261228000105_search_daily_day_index.sql` one on `search_daily (day)`. On a
single site every row stays on the default tenant and search behaves as
before.

In `host` mode the static search index (the Pagefind bundle) is off: it is one
bundle for the whole install, so cron no longer builds it, `/static/pagefind/`
answers `404` on every host, and the search page shows the server's results,
filtered to the site, without the browser search (and so without its facet
filters). No file under `PAGEFIND_OUTPUT_DIR`, nor under `pagefind/` in any
static directory, is served in `host` mode by any path. Cron empties the
index's change queue instead of draining it, and requests a full rebuild for
the day the install leaves `host` mode. A warning at startup says so. A
bundle built before the switch is left on disk, unserved; remove it by hand
if you want the space back.

**What to do.** Take the site offline (or drain to maintenance mode) before
running `trovato migrate`, replace every server with this release's binary,
then bring it back. Rolling back after the migration means restoring from
backup, as with any `_incompatible_` migration. Change your own SQL that writes
the two statistics tables with `ON CONFLICT (day, query)` or `ON CONFLICT
(day)` to name `(tenant_id, day, query)` and `(tenant_id, day)`.

### URL aliases, redirects and menu links are unique per site: planned downtime

**Who is affected:** anyone who upgrades by rolling image replacement rather
than planned downtime, and anyone with their own SQL that writes `url_alias`
or `redirect` with `ON CONFLICT`. Nobody running a single server with brief
downtime at each release needs to act.

**What changed.** Hosted tenancy part 3
([docs/design/hosted-tenancy.md](docs/design/hosted-tenancy.md)) lets two
sites each own the same alias, redirect source and menu link path.
`20261225000101_incompatible_url_alias_unique_per_tenant.sql` replaces the
unique index on `url_alias (alias, language, stage_id)` with one on
`(tenant_id, alias, language, stage_id)`. The previous release's config import
names the old key as its `ON CONFLICT` arbiter, so it would fail on aliases
against the new schema; the migration is therefore named `_incompatible_`, and
older binaries refuse to start against it. `20261225000103_menu_link_unique_per_tenant.sql`
widens `menu_link`'s unique index the same way (nothing in the previous release
names that one). The `trovato_redirects` plugin's `004_tenant_id.sql` adds
`redirect.tenant_id` and a unique constraint on `(tenant_id, source,
language)`: where several redirects shared one source and language, only the
newest was ever served, and the older ones are deleted (of two created in the
same second, the one with the highest id is kept, which may not be the one
that was served). A redirect saved with
a source and language the site already has is now refused instead of being
stored behind the newer one. `20261225000102_file_reference_tenant_id.sql`
adds `file_reference.tenant_id`, filled from each reference's item.

**What to do.** Take the site offline (or drain to maintenance mode) before
running `trovato migrate`, replace every server with this release's binary,
then bring it back. Rolling back after the migration means restoring from
backup, as with any `_incompatible_` migration. Change your own SQL that writes
`url_alias` with `ON CONFLICT (alias, language, stage_id)` to name
`(tenant_id, alias, language, stage_id)`. Before upgrading, this finds the
redirects the plugin migration will delete:

```sql
SELECT source, language, count(*) FROM redirect
 GROUP BY source, language HAVING count(*) > 1;
```

### MCP tools come from the kernel's tool registry: new names, strict input, structured results

The ten content MCP tools are now registered kernel tools, run by the kernel's invoker,
and `GET /api/v1/tools` serves the same registry. This affects every MCP client
and any script that reads the MCP tool list. Run `tools/list` against your
current server to see what you call today.

- **Names changed.** `list_items` is `item_list`, `get_item` is `item_get`,
  `create_item` is `item_create`, `update_item` is `item_update`, `delete_item`
  is `item_delete`, `search` is `search_query`, `list_content_types` is
  `content_type_list`, `list_categories` is `category_list`, `list_tags` is
  `category_list_tags`, and `run_gather` is `gather_run`. Update any client
  configuration or allow list that names a tool. The stage tools new in this
  release are `stage_list`, `stage_review`, `stage_publish` and
  `stage_discard`.
- **Input is validated against the full schema.** An unknown property, a wrong
  type or a malformed UUID is refused, naming the offending value by JSON
  Pointer (`/id`), before the tool runs. Optional parameters are published as a
  type union with `null` (`["integer", "null"]`) rather than `nullable: true`.
- **Results are structured.** A call answers with `structuredContent` (the
  JSON the tool returns, described by the tool's `outputSchema`); the text block
  carries the same JSON, compact rather than pretty printed. `item_delete`
  answers `{"id": ..., "deleted": true}` instead of a sentence. Item content
  fields are unchanged.
- **Permissions are read on every call.** A role change takes effect on the next
  call rather than at the next session, and a tool the caller may not call is
  not listed. `item_get`, `item_update` and `item_delete` now take
  `access content`, as the item JSON API does; `item_create` takes
  `create content`.
- **A new table, `tool_invocation`, records every call.** The migration adds the
  table and nothing reads it in the previous release, so a rollback is safe.
  Retention is the site config key `tools.audit_retention_days` (default 90);
  cron prunes older rows. Reads by an interactive browser session are not
  recorded; everything else is. `/admin/reports/tools` (`administer site`) lists
  and filters the record.
- **Calls are rate limited per user and surface**: 600 reads and 120 writes per
  minute.

### Feeds that share an Atom path are all served; saving a second one is refused

Two feed paths whose Atom sibling is the same (`/blog/feed` and
`/blog/feed.xml` both give `/blog/feed.atom`) are now both served as RSS. Before,
the second was dropped entirely, and which one survived changed from start to
start. Within one gather the two paths share one Atom document. Across two
gathers, the gather whose query id sorts first serves the Atom document and
the other is served as RSS only.

Who it affects: a site with such a pair across two gathers. Its next save of
either gather, in the admin form or through `trovato config import`, is refused
with an error naming the other gather and the path. To find out before you
upgrade, look in the current release's startup log for `skipping duplicate
feed path`: each such line names a gather whose feed path collided, on its RSS
path or its Atom path. After the upgrade the same pair logs `serving feed as RSS
only` or `skipping feed path already served`, naming both gathers. The fix: rename one of the two paths, so that their
Atom siblings differ (for example `/blog/feed.xml` to `/blog/rss.xml`), or move
both paths into one gather's `feed.paths`.

### Stored redirects under `/user/` are served again, except over kernel account routes

Who: a site with redirects whose source is under `/user/`, such as the
`/user/1`, `/user/1/track` and `/user/1/track/feed` profile paths a Drupal
import brings. What changed: the previous release skipped every stored
redirect under `/user` and refused writing a new one there, so those rows sat
in the `redirect` table and the request answered 404. Now a redirect under
`/user/` is served and can be written through the admin form, the API and
`trovato import`, unless its source is a route the kernel itself serves there
(`/user/login`, `/user/logout`, `/user/register`, `/user/password-reset`,
`/user/verify/<token>`, `/user/profile` and every other account page, and a
real account's `/user/<uuid>`). Those are never redirected away, whatever the
row's status code, and a write of one is refused as a kernel path, now by the
importer too. A URL alias under `/user` stays refused, `/user/1` included:
alias resolution never serves that prefix. A site that imported Drupal
`/user/N` redirects needs no action: they work as soon as the new release
serves.

### The default log no longer writes each request at DEBUG

Who: a site that runs the kernel with no `RUST_LOG`. What changed: the
default filter is `info,sqlx=warn`, where it was
`info,tower_http=debug,sqlx=warn`, so the kernel no longer writes two DEBUG
lines (request started, request finished) for every request. INFO and above,
the startup lines among them, are logged as before. A site that sets
`RUST_LOG` itself sees no change. To log every request again, set
`RUST_LOG=info,tower_http=debug,sqlx=warn`.

### trovato_ai field rules now live under `plugin.trovato_ai.field_rules`

Who: sites that enable `trovato_ai` and use its AI field rules. What changed:
the plugin read its rules with raw SQL on `site_config`, which a plugin may not
read, so no rule was ever applied. It now reads the plugin variable
`field_rules`, stored under the site config key `plugin.trovato_ai.field_rules`
(a config set file `variable.plugin.trovato_ai.field_rules.yml`). Migration
`20261221000101_copy_trovato_ai_field_rules_to_plugin_variable` copies a row
keyed `trovato_ai.field_rules`, if one exists, to the new key when the new key is
unset, and leaves the old row in place. To check whether it affects you:
`SELECT key FROM site_config WHERE key = 'trovato_ai.field_rules'`. A rule that
was stored but never ran will start running on the next item save, so read the
value before you upgrade. Rolling back leaves the copied row unused.

### Groups: four new tables, two triggers, and `bypass group access`

Who: every site. What changed: migration `20261219000101_create_groups`
adds the group tables (`group_type`, `group_relationship`,
`group_membership_role`, `group_stats`) and two triggers that take a deleted
item or user out of every group. It is additive: the previous release keeps
working beside it, and a rollback leaves the tables unused.

The migration grants the new site permission `bypass group access` to every
role that holds `administer site`. A superuser holds it implicitly.

Nothing else changes until a site defines a group type: with none, item
access, Gather's SQL and its query counts are what they were. Once a group
type exists, an item placed in one of its groups is decided by group
permissions for every operation the type governs, whatever site permissions
a user holds. One gap remains until B298b: `/sitemap.xml` still lists
published items in private groups. See [docs/groups.md](docs/groups.md).

### A site's own comment template: `csrf_token` and `_csrf` are deprecated

**Who is affected:** a site whose theme or `TEMPLATES_DIR` overrides
`elements/comments.html` and draws its own comment form.

**What changed.** When the comment form moved onto the form pipeline (B83) in
this release, the thread context stopped carrying `csrf_token` and gained
`comment_form`, the stock form already rendered; and the comment submit route
stopped accepting a form encoded post whose token is in `_csrf`, wanting the
pipeline's `_token` with its `_form_build_id`. A site template printing
`{{ csrf_token }}` then failed to render for every signed in viewer allowed to
post, and the thread disappeared for them while anonymous readers still saw
it. Both names are back, as deprecated aliases, for one release:

- `csrf_token` in the `elements/comments.html` context holds the comment
  form's own `_token`. It is not a second token: posting either one spends
  it.
- The comment submit route (`POST /api/v1/item/{id}/comments`, and only that
  route) accepts the token in a `_csrf` field when the post has no `_token`,
  checked exactly as `_token` is: single use, tied to the session, an hour
  long, and a missing or wrong value refused.

A `_csrf` post without a `_form_build_id` (as a hand written form has) has
no saved form state: a
plugin's `tap_form_validate` and `tap_form_submit` see it as the stock
`comment_form` with the stock fields, and a field a plugin added through
`tap_form_alter` (which the hand written form does not draw anyway) is not
passed on. A `_csrf` post that does carry a `_form_build_id` is checked by
the pipeline exactly as a `_token` post is, saved state included. Another
reason to move to `comment_form`.

Both are removed in **0.107.0**. Instead, print the stock form with
`{{ comment_form | safe }}`, which carries `_token` and `_form_build_id` and
reaches plugins' `tap_form_alter`; or, for a form of your own, post the
pipeline's `_token` and `_form_build_id` from it.

A comment template that fails to render is no longer silent either: the site
log gets an `error` line naming the template and Tera's message (once per
template per process), and a viewer holding `administer site` sees "This
site's comment template failed to render" in the thread's place. Everyone
else sees the page without the thread, as before.

The variables `elements/comments.html` is given are listed in
`docs/tutorial/part-03-look-and-feel.md`, under "The comment thread", and a
test fails if one is removed.

**How to find out.** `grep -rn "csrf_token\|_csrf" <your templates>/elements/comments.html`
finds a template using either name. Replace the hand written form with
`{{ comment_form | safe }}` before upgrading to 0.107.0.

### `Link`, `List` and `Telephone` field kinds

**Who is affected:** a plugin that matches on `FieldType`.

**What changed.** **API change:** `trovato_sdk::types::FieldType` has three new
variants: `Link` (a hyperlink, stored as `{"uri", "title"?, "new_tab"?}`, its
`uri` an absolute `http`/`https` URL or a local path, `title` omitted when
empty and `new_tab` omitted when false), `List` (one choice from a fixed set,
stored as the chosen key, with the allowed keys and labels in
`FieldDefinition::settings.allowed_values`, built with the new
`FieldDefinition::allowed_values(&[(key, label), ...])`), and `Telephone` (a
phone number, stored as `{"value": "<as entered>", "e164": "+<digits>"?}`, its
`e164` filled in on write when the number has a recognisable country prefix).
As with `CategoryReference` in 0.105, this is additive: `FieldType` was already
`#[non_exhaustive]`, so a plugin with an exhaustive `match` on it was already
impossible to compile against this SDK, and stays that way; a plugin that only
constructs field types, or already has a `_` arm, is unaffected.

Every write path checks the three kinds the same way: the admin form, the item
API, `save-item`, `config import` and `trovato import` all refuse a `Link`
whose `uri` is not an absolute `http`/`https` URL or a local path (a
`javascript:`, `data:`, `mailto:` or protocol-relative `//host` value among
them), a `List` value that is not one of the field's allowed keys, and a
`Telephone` value with any character other than digits, spaces and
`+ ( ) - . /`. The item page renders a `Link` as an anchor (its scheme
re-checked at render, never trusted from storage), a `List` as its label, and
a `Telephone` as a `tel:` link; both search backends index a `Link`'s title and
a `List` value's label, never a `Link`'s `uri` or a `Telephone` number. Gather
can filter on a `List` field: a single value field compares by key with
`equals`, a multi value field matches with the existing JSONB array
containment condition, and an exposed filter on a `List` field, left at its
default widget, renders as a select of the field's allowed values rather than
a free text box.

`item_search_vector` is replaced by a migration that adds these two kinds to
what it indexes; no reindex is needed, since no field could hold either kind
before this release.

**How to find out.** Nothing to look for: `FieldType` is `#[non_exhaustive]`,
so every match on it outside the SDK already has a `_` arm and compiles
unchanged. A plugin that wants to handle the three new kinds itself, rather
than let them fall into that arm, finds its matches with
`grep -rn "FieldType::" src` in its own source.

### An operator can let one plugin reach one private destination over HTTP

**Who is affected:** nobody, unless you set the new `PLUGIN_HTTP_PRIVATE_ALLOW`
server setting yourself.

**What changed.** A plugin's outbound HTTP has always refused a private or
loopback destination (the SSRF fence), with no override. A new setting,
`PLUGIN_HTTP_PRIVATE_ALLOW`, lets an operator name one plugin, one
private/loopback destination and one port it may reach, for example a
self-hosted Varnish cache a purge plugin needs to reach. It is empty by
default, which is exactly today's behaviour: no plugin reaches a private or
loopback address, and nothing changes unless you set it. See
[docs/plugin-development.md](docs/plugin-development.md#reaching-private-addresses-from-plugins)
for the syntax and what still can never be reached this way.

**How to find out.** You are unaffected unless `PLUGIN_HTTP_PRIVATE_ALLOW` is
set in your environment.

### An item's own comment override; `set item comment status` is a new permission

**Who is affected:** an operator who wants a non administrator to close or
hide comments on individual items; a plugin that reads or writes items through
`get-item` or `save-item`.

**What changed.** `item.comment_mode` is a new, nullable column: `NULL` is
`inherit` (use the content type's own `comment_mode` setting, B159), the only
value any existing item holds, so nothing about an existing item's comments
changes. A non null value, `open`, `closed` or `hidden`, wins over the type's
setting for that item alone, resolved by one function
(`content::comment_settings::effective_mode`) that every comment surface now
reads through: the item page's thread, every write route (the form and the
JSON API, replies included), the comment listing API and the search index.

The item form shows a "Comments" control to a holder of the new permission
`set item comment status`, granted to no role by migration; an administrator
holds it implicitly, as every permission does. A site that wants an editor to
set it on their own items grants the permission to that editor's role.

`get-item` and `save-item` carry `comment_mode` the same way they carry every
other item field, so a plugin can read and set it. `trovato import`'s `item`
record takes a `comment_mode` key too, so a site migrated from Drupal 6
carries `node.comment` across: `0` (disabled) maps to `hidden`, `1` (read
only) to `closed`, `2` (read and write) to `open`.

**How to find out.** Nothing to check before upgrading: the column is
nullable with no default read by any released code, so every existing item
answers `inherit` and behaves exactly as it did. After upgrading, grant
`set item comment status` to any role other than an administrator that should
be able to use the new control.

### Search needs `access content` and counts only what it shows

**Who is affected:** visitors holding `search content` without
`access content`, now refused search; and a non-superuser who searched
internal stages, or their own unpublished items opened by a type-specific
permission or a plugin such as `trovato_blog`. See
[docs/admin-permissions.md](docs/admin-permissions.md#search).

**How to find out.** Look for roles holding `search content` but not
`access content`. The stock `anonymous user` and `authenticated user` roles
hold both. Authors of blog posts who should keep finding their own drafts in search
need `view own unpublished content` on their role.

### Edge caching headers (B303): private by default, public opt-in

**Who is affected:** every deployment, for the private half; only one that
sets `EDGE_CACHE_S_MAXAGE`, for the public half.

**What changed.** A response to a signed-in visitor, a caller holding an
`Authorization` header, a form POST, or anything that sets a cookie, now
answers `Cache-Control: private, no-store` wherever the route itself set no
`Cache-Control`. This is new: before B303 those responses carried no
`Cache-Control` at all. Nothing else about them changed: no cookie, no
header, no body is different, and a correct cache was never supposed to
store a personal response anyway, so this should be invisible to every
visitor and tightens, not loosens, what a misconfigured intermediate cache
could have done with one of these pages.

An anonymous page is unaffected until `EDGE_CACHE_S_MAXAGE` (seconds for a
shared cache) is set above 0: that is the switch that turns on `Cache-Control:
public` and a cache tag header (`EDGE_CACHE_TAG_HEADER`, default
`Surrogate-Key`) for an anonymous, cookie-free `GET`/`HEAD` that answers 200
with HTML in a language the URL alone decided. Unset, as every existing
deployment is, nothing changes. See `docs/deployment/cdn.md` before setting
it: it covers which pages qualify, the tag vocabulary, and how to configure
Cloudflare (or another CDN) to respect these headers and accept a purge.

**How to find out.** Nothing to grep for; this is a runtime behavior change,
not an API change. Set `EDGE_CACHE_S_MAXAGE=0` (the default) to keep every
anonymous page exactly as it rendered before.

### `site_config`'s primary key widens to `(tenant_id, key)`: planned downtime

**Who is affected:** anyone running more than one server (see
[docs/deployment/multi-server.md](docs/deployment/multi-server.md)) or who
upgrades by rolling image replacement rather than planned downtime. Nobody
running a single server with brief downtime at each release needs to act.

**What changed.** `20261217000002_incompatible_site_config_tenant_pk.sql`
drops `site_config`'s `key`-only primary key and replaces it with
`(tenant_id, key)`, so a second tenant (host-based tenancy,
[docs/design/hosted-tenancy.md](docs/design/hosted-tenancy.md)) can hold its
own row for a key the default tenant already set. The previous release's
`SiteConfig::set`/`config_storage::direct::save_variable` both write
`ON CONFLICT (key)`, which needs a unique constraint on `key` alone; this
migration removes it, so a previous-release server still running against the
new schema would fail every settings write with a constraint-violation error
until it is replaced. This could not be staged as an expand-then-contract
pair across releases within one change, so the migration is named
`_incompatible_`: older binaries refuse to start against the new schema
(`MIGRATE_ON_START=false`, to become ready) rather than corrupt writes.

**What to do.** Take the site offline (or drain to maintenance mode) before
running `trovato migrate`, replace every server with this release's binary,
then bring it back. Do not roll this migration out as a rolling,
zero-downtime deploy. Rolling back after this migration has run means
redeploying the previous binary on the *new* schema, which it cannot write
to; restore from backup instead, as with any `_incompatible_` migration.

Your own SQL that writes `site_config` with `ON CONFLICT (key)` (a deploy
script, a seed file) fails the same way after this migration; change it to
`ON CONFLICT (tenant_id, key)`. A bare `WHERE key = ...` read still works on
a single-site install, which has only the network's rows.

### A `custom_html` tile is sanitized by its text format; `full_html` keeps a plain search form

**Who is affected:** a site with a `custom_html` tile whose body is a form,
in particular a sidebar search box migrated from another site.

**What changed.** Since the sanitizer was folded onto one pipeline
(`FilterPipeline`, B85b), every `custom_html` tile body is cleaned by its text
format exactly like any other stored HTML, and every format's allowlist,
`full_html` included, stripped `<form>`, `<input>`, `<button>`, `<label>` and
`<select>`. A tile body that held a plain HTML search form, such as a Drupal
site's "search" block carried over by an import, rendered with no form at
all, and the only way around it was a per-tile template override
(`elements/tile--custom_html--{machine_name}`), which a migrated site has no
reason to know exists.

`full_html`'s allowlist now keeps a simple GET search form: `form`, `input`,
`button`, `label`, `select`, `option`, `fieldset` and `legend`, each with a
narrow attribute list (see the doc comment on `TRUSTED_HTML_BUILDER` in
`crates/kernel/src/content/filter.rs`). A form's `action` is kept when it
is a path on the site (`/search`) or an absolute URL on the site's own
origin as `SITE_URL` gives it (`https://www.example.org/search`, written out
as `/search`); any other `action`, including a relative one with no leading
`/` such as `./search`, is dropped. A form whose method is anything but GET
(a pasted login or sign-up form) keeps its markup but is made inert with
`method="dialog"`, so it submits nothing rather than sending its fields in a
URL. An event handler, or an `input` of a type other than `text`, `search`,
`submit`, `checkbox` or `radio`, loses that attribute. Every other format is
unchanged: a form pasted into `filtered_html` or `plain_text` still
disappears entirely.
Which roles may use `full_html` is unchanged.

A site whose search box is a hand-written form in a `custom_html` tile should
replace it with the new built-in "Search form" tile instead (`tile_type:
search_form`), which needs no text format and no HTML at all: a label and a
placeholder are its only settings.

**How to find out.** `SELECT machine_name, config->>'body' FROM tile WHERE
tile_type = 'custom_html' AND COALESCE(config->>'format', '') <> 'full_html'
AND config->>'body' ILIKE '%<form%'` finds a tile whose form is still being
stripped in a less permissive format, including a tile saved with no
`format` at all (an imported one, for example), which renders as
`filtered_html`.

### Accounts gain a `display_name` column

**Who is affected:** nobody who does not use it. No action needed.

**What changed.** `users` gains `display_name VARCHAR(255) NOT NULL DEFAULT ''`,
an expand migration: every existing account's `display_name` is empty, which
means "not set", so every page renders exactly as before until an account or
an administrator sets one. A set display name is shown to readers in place of
the login name (item bylines, comments, feeds, "Logged in as"); the login name
itself never changes and stays what signs an account in.

### The password minimum now counts characters, and a maximum age can be set

**Who is affected:** sites whose members set passwords in a script that uses
more than one byte per character (most non Latin scripts, and accented
letters). No action is needed on upgrade: existing passwords keep signing in,
since the rule is checked only when a password is set.

**What changed.** The fixed rule was 12 to 128 *bytes*. The site's password
policy (`/admin/config/people/security`, `administer site`) now sets the
minimum, 12 by default, and both limits count *characters*. A password of six
two byte characters is 12 bytes, so it passed before and is refused now; a
password of more than 128 bytes but at most 128 characters was refused before
and is accepted now. The policy also offers required character classes and a
maximum age in days, all off by default. It is stored as one site setting,
`password_policy`.

`users` gains `pass_changed TIMESTAMPTZ`, an expand migration, nullable with
no backfill: nobody knows when an existing password was actually set, so every
existing account's `pass_changed` is `NULL` until it next sets or changes a
password. A maximum age counts from `pass_changed`. Only an account whose
`pass_changed` is `NULL` counts from the moment the maximum age was switched
on instead; an account that has changed its password since the upgrade counts
from that change, and is expired at its next password sign in if that change
is already older than the maximum age.

### `full_html` renders more markup than before

**Who is affected:** a site with stored `full_html` content, in particular
content migrated from an older site.

**What changed.** `full_html`'s allowlist now keeps legacy presentational
markup it used to strip: the `font` tag with `color`, `face` and `size`;
`a[name]`; `img[border hspace vspace]`; table and cell presentation
attributes (`border`, `cellpadding`, `cellspacing`, `width`, `bgcolor`,
`valign`, `height`, `nowrap`; `align` was already kept); and a `style`
attribute, limited to a small allowlist of properties (color, font and text
styling, box layout and spacing, not `position`). A `margin`, `float` or
`width` can still make an element overlap the content around it. This is
presentational only: nothing that was
dangerous before is allowed now, a `style` declaration whose value contains
`url(`, `expression(`, a `javascript:` scheme, a backslash escape or a `/*`
comment is still dropped regardless of its property. A site that relied on
`full_html` silently stripping this markup, or that added its own `| safe`
to work around the stripping, should review stored content for anything
that now renders differently.

### `SERVE_UNMANAGED_FILES`, for a ported or hosted site

**Who is affected:** nobody by default. A site migrated from another CMS, or
any site whose files directory or bucket can hold an object with no
`file_managed` row, should read this and set `SERVE_UNMANAGED_FILES=false`.

**What changed.** A new setting, `SERVE_UNMANAGED_FILES` (`true` or `false`,
default `true`). `/files/` and an image style derivative have always served a
stored path with no `file_managed` row as a plain file (an "unmanaged" path),
which is fine on a site where every file arrived through an upload or
`trovato import`'s `file` record. It is not fine on a site ported from
another CMS: a migration copies files into the store before the importer
ever runs, and until every one of them has a `file` record, an unregistered
file (a Drupal `private://` file, for instance) is world readable through the
plain file route. Setting `SERVE_UNMANAGED_FILES=false` makes a path with no
row `404`, before storage is ever read, instead. Set it back to `true` only
once every migrated file has been imported. The default keeps every existing
site serving exactly as it does today.

`trovato import`'s `file` record (B184) now reads, measures and validates the
file it registers through the site's own file store (`FileStorage::read`)
rather than the local filesystem directly, so it also works on a site with
`FILE_STORAGE=s3`. The record's input contract (a relative path, no `..`, no
absolute path) and the row it writes are unchanged; on a local directory the
same symlink containment check runs as before.

**How to find out.** If your site was migrated from another CMS, or you are
not certain every file in the store has a `file` record, set
`SERVE_UNMANAGED_FILES=false` after the import finishes. The status report's
file system section shows the setting's current value.

### An anonymous visitor's AI search spend now has a default cap

**Who is affected:** a site with the `trovato_ai` plugin enabled, AI search
switched on, and no entry for the anonymous role under `/admin/system/ai-budgets`
for the provider AI search uses. If the anonymous role already has an entry
there for that provider, including an explicit `0` (unlimited), nothing here
applies to you.

**What changed.** `POST /api/v1/search/expand`, `/summarize` and `/followup`
ask for the `use ai` permission, which a default install grants to every role
that may search, the anonymous role included. An anonymous visitor's calls
were metered against the `anonymous user` role's configured limit for the
provider, and a site that had never configured one got unlimited: `0` and
"no entry at all" meant the same thing. They no longer do. An unconfigured
anonymous role now gets a default cap, `DEFAULT_ANONYMOUS_TOKEN_LIMIT` (100,000
tokens per budget period), on the provider AI search resolves. An explicit
configured value, `0` included, keeps its old meaning exactly.

**What you will notice.** A site whose anonymous traffic to the AI search
endpoints was already under 100,000 tokens a period notices nothing. One
above it starts seeing search summaries and follow-ups refused with 429 once
anonymous visitors collectively cross the cap for the period, until the next
period starts. If the budget settings' **Action When Limit Exceeded** is
**Allow with warning**, the cap only logs and the calls continue. A blank anonymous cell on the budget form uses the default cap.

**What to do.** If you want anonymous AI search spend to stay unlimited,
set it explicitly: open `/admin/system/ai-budgets` and give the `anonymous
user` role a limit of `0` for the provider AI search uses. If you want a
different cap, set that instead.

### `AdminNavDefinition` is `#[non_exhaustive]`, with a new `keywords` field

**Who is affected:** a plugin that builds `trovato_sdk::types::AdminNavDefinition`
with a struct literal instead of `new` and its builders, or that destructures
one with a pattern listing every field.

**What changed.** **API change:** `AdminNavDefinition` has a new field,
`keywords: Vec<String>`, set through a new builder, `.with_keywords(...)`, next
to the existing `.card(...)`. The kernel feeds a plugin's keywords into admin
search and the quick search palette the same way it feeds a kernel admin
page's own keywords, so a plugin page can now be found by a word that is in
none of its label, section or card description. `AdminNavDefinition` is also
`#[non_exhaustive]` now, so a future field is additive and needs no second
breaking bump. Two kinds of code stop compiling against this SDK. One builds
the value with a struct literal (`AdminNavDefinition { section: ..., label:
..., .. }`) and must move to `AdminNavDefinition::new(...)` and the builders.
The other destructures it with a pattern that names every field
(`let AdminNavDefinition { section, label, href, permission, card_description }
= def;`) and must end the pattern with `..`, or read the fields directly.
Code that only builds with `new` and the builders and reads fields by name
is unaffected.

The kernel trims each keyword and keeps at most 20, each at most 255 bytes;
a blank or longer one, or any past the twentieth, is dropped with a warning
in the log, and the page keeps its link and card.

**How to find out.** `grep -rn "AdminNavDefinition {" plugins/*/src` in an
out of tree plugin finds both kinds.

### The Redis v1 queue is gone, and `/cron/status` changed shape

**Who is affected:** anyone who reads `/cron/status`, or who looks after the
site's Redis.

**What changed.** The kernel no longer has a Redis backed job queue. Every
cron run used to pop from two Redis lists, `queue:email:send` and
`queue:search:reindex`; nothing in the kernel or its plugins has written to
either since mail moved to the outbox. Cron no longer reads them, and the
`process_queues` entry is gone from the cron report's task list. Background
jobs are in the `plugin_queue` table and mail in `mail_outbox`, as before.

The two keys can be deleted. On each site's Redis database:

```sh
redis-cli -u "$REDIS_URL" DEL queue:email:send queue:search:reindex
```

Nothing else in Redis changes: sessions, rate limits, the cache and cron
locks stay where they are.

**API change: `/cron/status`.** The response lost `queue_lengths` (the
lengths of those two lists, which nothing has filled since the mail outbox
landed) and gained
the counts of the two real queues, each by status:

```json
{
  "last_run": { "timestamp": 1764600000, "hostname": "web-1", "result": "...", "time_ago": "3 minutes ago" },
  "plugin_queue": { "ready": 0, "claimed": 0, "dead": 0 },
  "mail_outbox": { "queued": 0, "sending": 0, "sent": 12, "failed": 0, "suppressed": 0, "cancelled": 0 }
}
```

`plugin_queue` or `mail_outbox` is `null` when its count could not be read,
so a database error never reads as an empty queue. The route still needs
`administer site`. A monitor that watched `queue_lengths` for a backlog
should watch `plugin_queue.ready` and `mail_outbox.queued` instead; to alert
on work that will not be retried, watch `plugin_queue.dead` and
`mail_outbox.failed`.

### Deleting an account deletes its content; the data export is an archive (behavior change)

**Behavior change.** **Who is affected:** every site that deletes accounts,
and anything that links to or fetches `/user/data-export`.

**What changed.** Deleting an account now removes the account's items, their
revisions and every comment on them, its comments on items that survive, and
the files it uploaded, even a file another person used in an item. A comment
that has replies is left as an empty "Comment deleted" placeholder so the
thread keeps its shape. The account's revisions of other people's items stay
in their history under the anonymous author. Plugin audit records about the
account are pseudonymized by default; **Site settings** has the choice. The
confirmation, on the profile and on the people page, shows the counts first.
[docs/privacy/account-deletion.md](docs/privacy/account-deletion.md) says it
in full. `/user/data-export` now queues a private archive of the account's data
and uploaded files, and the small JSON download moves to
`/user/data-export.json`.

Migrations `20261229000100_create_data_export_job` and
`20261229000101_account_erasure` add the export job table, the queue of file
removals storage has not confirmed yet, a `tombstone` column on `comment`, and
the table that holds the site key for pseudonymized records. All are additive,
so the previous release keeps working on the migrated database.

**What to do.** Before deleting an account whose content should stay, move
that content to another author first. Update any link or script that fetched
the JSON from `/user/data-export` to use `/user/data-export.json`.

### Staged copies become stage revisions when you migrate

**Who is affected:** a site that uses stages and holds a change to a Live item
in a stage.

**What changed.** A change to a Live item made in a stage used to be held as a
copy of the item on that stage. It is now a revision of the item that only the
stage sees. Migrations `20261224000100` to `20261224000103` convert what is
already stored. Each staged copy becomes a pending revision of its Live
original in the same stage. The stage's aliases and menu links to the copy move
to the original's path, and the copy's comments and file references move to
the original. The copy's translations cannot become part of a revision, so
they are kept in the `stage_retired_copy_translation` table rather than
dropped. Two kinds of copy are set aside first. A copy its own stage deletes is
removed, as that stage's publish would have removed it. A copy of another
site's item, which only imported data can hold, stays an item of its own.

**What to do.** Run this release's migrations with the conversion's report
let through to the log. It is a PostgreSQL notice, which the default log
filter (`info,sqlx=warn`) drops:

```sh
RUST_LOG=info,sqlx=warn,sqlx::postgres::notice=info trovato migrate
```

Set the same `RUST_LOG` on the server instead if it migrates on start. The
report says what was converted and what was set aside. Review a stage before
publishing it after the upgrade, with `trovato stage review <stage>`.

### The admin sort order needs PostgreSQL with ICU

**Who is affected:** a site on a PostgreSQL server built without ICU support.

**What changed.** Migration `20261218000001_trovato_natural_collation` creates
the ICU collation `trovato_natural`, so the admin content and people lists
sort "Post 2" before "Post 10". Migrations `20261218000002` and
`20261218000003` build the indexes that serve those sorts, concurrently. The
official PostgreSQL images and the usual packaged and hosted servers include
ICU. A server built without it fails the first migration.

**What to do.** Nothing on a packaged or hosted PostgreSQL. On a server built
from source, confirm it was built with ICU before you upgrade.

### New permissions, granted where the old behaviour came from

**Who is affected:** a site that manages roles by hand.

**What changed.** Three migrations add permissions and grant them so that
nothing a role could do before is lost. `view timers` and `administer timers`
(the timers report) and `publish stages` (review, publish and discard a stage)
go to every role that holds `administer site`. With `trovato_contact` enabled,
`access site-wide contact form` goes to the anonymous and authenticated roles,
because the contact form was open to everybody before the permission existed.
Each grant runs once, so a permission you later revoke stays revoked.

**What to do.** Nothing, unless a role should not have one of them. Revoke it
on the permissions page.

### `access files` and `administer files` now serve every file

**Who is affected:** a site that grants `access files` or `administer files`
to a role other than the administrators.

**What changed.** A holder of either permission is now served every file at
`/files/`, whatever item holds it, as the admin file screens and the media
browser already listed every file to them. Before, only an administrator was
served a file that the item check would refuse, such as one on an unpublished
item or in a private group's item.

**What to do.** Before upgrading, check which roles hold these two permissions
on the permissions page. Revoke them from any role that should not read the
files on content it cannot otherwise see.

## v0.105.0 — 2026-11-25

### A `CategoryReference` field kind; `FieldType` is `#[non_exhaustive]`; cardinality is enforced on every write

**Who is affected:** a plugin that matches on `FieldType`; anyone who writes
items through the item API, a plugin's `save-item` or `config import`; a site
whose stored items hold more values than a field's `cardinality` allows.

**What changed.** **API change:** `trovato_sdk::types::FieldType` has a new
variant, `CategoryReference(String)`, naming a category; its value is a JSON
array of tag uuid strings, whatever the cardinality. `FieldType` is now
`#[non_exhaustive]`, so that field kinds added later are additive. A plugin
with an exhaustive `match` on it stops compiling against this SDK until it adds
a `_` arm; a plugin that only constructs field types, or already has a `_` arm,
is unaffected. Both changes ship in 0.105.0, with the rest of plugin API
`(0, 105)`, and change nothing in a released version, so the plugin API version
does not move again for them. `save-item` has a new error, `ERR_ITEM_INVALID_FIELDS` (-65).

Behaviour changes that follow: every item write (the item forms, the item API,
`save-item`, revert and `config import`) refuses more values than a field's
`cardinality` allows (a JSON array counts its elements; anything else counts as
one) and, for a `CategoryReference` field, any value that is not a tag of its
category. The item API answers 422 naming each value, `save-item` returns -65,
and `config import` fails the set before writing anything. Only written values
are judged: nothing stored is rewritten, and an update that leaves a field as
it was does not re-check it.

**How to find out.** Items that hold more values than a field now allows (run
per type and field, `N` being the field's `cardinality`):
`SELECT id FROM item WHERE type = '<type>' AND jsonb_typeof(fields -> '<field>') = 'array' AND jsonb_array_length(fields -> '<field>') > N;`.
They stay as they are until someone edits that field. To find matches that
need a `_` arm: `grep -rn "match .*field_type" plugins/*/src`.

### Migrations can run as their own step; `/health` answers anonymous callers with its status only

**Who is affected:** anyone running more than one server, anyone running on
Kubernetes, and anyone reading `pool` or `services` from `/health`. A single
server with the default settings migrates and starts exactly as before.

**What changed.**

- `trovato migrate` applies pending kernel and plugin migrations under one
  Postgres advisory lock; `--status` and `--dry-run` change nothing. Plugin
  migrations, which took no lock before, now take the same one wherever they
  run.
- `MIGRATE_ON_START` (default `true`). Set to `false`, `serve` never changes
  the schema: it waits, alive and not ready, until `trovato migrate` has run.
  The `plugin`, `config` and `user` commands refuse to run on a kernel schema
  that is behind; once it is current, `plugin install`, `plugin migrate` and
  `config import` apply the plugin migrations they need, under the lock.
- An applied migration the binary does not know is accepted unless its name
  marks it incompatible, where it used to stop the server at boot. This is
  what makes a rollback by image work.
- `/health/live` and `/health/ready` are new. `/health` keeps its status code
  and `status` field. Its `postgres`, `redis`, `pool` and `services` fields now
  go only to a caller on loopback with no `X-Forwarded-For`, `Forwarded` or
  `X-Real-IP` header, or to one sending `Authorization: Bearer <HEALTH_TOKEN>`.
  Probes no longer count against the visitor rate limits.
- On SIGTERM the server reports not ready at once and keeps serving for
  `SHUTDOWN_DRAIN_SECS`. That is 5 under Kubernetes and 0 elsewhere, so a
  single server stops as fast as before.
- The image's `HEALTHCHECK` uses `/health/live`.

**How to find out.** If a monitor reads `pool` or `services` from `/health`
from another host, set `HEALTH_TOKEN` and send it as a bearer token. A probe
that only reads the status code needs nothing.

### One path per JSON capability; the item API takes `access content`

**Who is affected:** API clients of `/api/v1/user/export`, `/admin/queue/dlq`
or the item list; anyone relying on anonymous or role-less item reads.

**What changed.**

- `GET /api/v1/user/export` is removed. Use `GET /user/data-export`, the
  signed-in account's own export (once an hour).
- The dead-letter queue endpoints move from `/admin/queue/dlq...` to
  `/api/v1/queue/dlq...`, require `administer site`, and the list answers a
  page (`data`, `total`, `page`, `per_page`) instead of `{count, jobs}`.
- `/api/v1/items`, `/api/v1/items/{type}` and `/api/v1/item/{id}` require
  `access content`. For anyone but the site administrator the lists hold
  published items only, whatever `status` asks for.
- A title over 1000 bytes is refused on the item write paths, and a search or
  autocomplete `q` over 1000 bytes with 400.
- The item edit forms take the content lock while `trovato_content_locking` is
  enabled; a save under another editor's lock answers 409.

**How to find out.** Search clients for `user/export` and `admin/queue`, and
check that the role your API token's account holds grants `access content`.

### The JSON API is under `/api/v1`, and every list is `{data, total, page, per_page}`

**Who is affected:** any client of the kernel's JSON API or the MCP server: a
headless front end, a script, an integration. Not plugin routes, which keep
their paths, and not the site's own pages and scripts, which are updated.

**What changed.**

- Every kernel JSON endpoint is served under `/api/v1`: `/api/items` is
  `/api/v1/items`, `/api/tokens` is `/api/v1/tokens`, and so on, the rest of
  the path unchanged. The old unversioned paths still answer, from the same
  handlers, with a `Deprecation: true` header; they are removed at 2.0. The
  OpenAPI document is at `/api/v1/openapi.json` (the old path is an alias).
- `/api/search` and `/api/v1/search` are one search. It takes `q`, `page` and
  `per_page` (`limit` is an alias), searches the caller's stages as
  `/api/search` did, and answers `id`, `type`, `title`, `rank`, `snippet`,
  `url` per result.
- Every list answers `{"data": [...], "total": n, "page": p, "per_page": k}`
  and takes `page` and `per_page`, with `limit` and `offset` as aliases. That
  changes the body of:
  - `/api/v1/items`: `items` → `data`; `pagination.{total,page,per_page}` move
    to the top level; `total_pages` is gone (`ceil(total / per_page)`).
  - `/api/v1/search`: `results` → `data`; `limit`, `query`, `total_pages` gone.
  - `/api/v1/item/{id}/comments`: `comments` → `data`.
  - `/api/v1/query/{id}/execute`, `/api/v1/gather/query`: `items` → `data`;
    `total_pages`, `has_next`, `has_prev` gone.
  - `/api/v1/media/browse`: `items` → `data`, `page_size` → `per_page` (in
    the request too).
  - Bare arrays become pages: `/api/v1/items/autocomplete`,
    `/api/v1/items/{type}`, `/api/v1/content-types`, `/api/v1/queries`,
    `/api/v1/tokens`, `/api/v1/categories` and every tag list. A list that
    returned everything now returns its first page: 20 items of a type, 100
    categories, tags, gathers, tokens or content types, 50 comments; ask for
    more with `per_page` (up to each list's maximum) or `page`.
  - MCP: `list_items`, `search`, `run_gather`, `list_categories`, `list_tags`
    and `list_content_types` answer the same shape; `search` takes `page` and
    `per_page` beside `limit` and `offset`.

The deprecated aliases answer in the new shapes too: an alias keeps a path
working, not an old body.

**How to find out.** Search the client for `/api/` and for `.items`,
`.pagination`, `.results`, `.comments` and `page_size` read from an API
response. A request to an unversioned path in the server's access log, or a
`Deprecation` header in the client's, is a call to move.

### A config export never contains a secret; plugin API 0.105

**Who is affected:** anyone who moves a site with `trovato config export` and
`config import`, and in particular anyone with webhooks, OAuth clients or the
`trovato_captcha` Turnstile key; a plugin whose config tables hold a secret;
anyone pinning the plugin API version.

**What changed.**

- Export no longer writes a secret, in any form. Where one belongs, the file
  holds a reference to an environment variable instead:

  ```yaml
  # webhook.0193a5a0-0092-7000-8000-000000000004.yml
  secret: env:TROVATO_SECRET_WEBHOOK_0193A5A0_0092_7000_8000_000000000004_SECRET
  ```

  The name is always `TROVATO_SECRET_<TYPE>_<ID>_<COLUMN>`, upper case, with
  every other character as `_`. An empty secret is left out of the file. This
  covers `webhook.secret`, `oauth_client.client_secret_hash`, the variable
  `plugin.trovato_captcha.turnstile_secret_key`
  (`TROVATO_SECRET_VARIABLE_PLUGIN_TROVATO_CAPTCHA_TURNSTILE_SECRET_KEY_VALUE`)
  and, if an older import put it back, `smtp_password`.
- Import resolves each secret before it writes anything, first match wins:
  1. the target already holds a value for it: that value is kept;
  2. the variable the file names is set in the environment of
     `trovato config import`: its value is stored. For an OAuth client the
     variable holds the plaintext client secret, which import hashes; the
     plaintext is never stored;
  3. otherwise import fails, naming each variable to set, and writes nothing.

  So re-importing an export onto the site it came from needs no variable, and
  importing into a fresh install needs one per secret. The variables are read
  by the import only; the server does not need them.
- A file that holds a secret in the clear, as every `webhook` and
  `oauth_client` file from an export made before this release does, is refused,
  whatever the target holds. Re-export from the source site, or replace each
  value with the `env:` reference the error names.
- A plugin names its secret columns beside its config tables (see the plugin
  development guide). The key is additive and part of plugin API
  `(0, 105)`: a plugin that declares `secret_columns` should declare
  `api_version = "0.105"`, which a 0.104 kernel refuses cleanly. A config
  table column whose name says it holds a credential (`secret`, `password`,
  `api_key`, ...) is treated as a secret even when undeclared, and export
  warns.

**How to find out.** `grep -rl 'secret:\|client_secret_hash:' <export dir>`
on an export made before this release: every file it lists holds a secret in
the clear. Remove that directory from any repository it was committed to,
rotate the webhook secrets and OAuth client secrets it held, and export again.

### HSTS behind a TLS proxy needs the proxy in `TRUSTED_PROXIES`

**Who is affected:** a site served over HTTPS through a proxy that terminates
TLS (nginx, Caddy, a load balancer, a Kubernetes ingress, a CDN) and does not
list that proxy in `TRUSTED_PROXIES`. Find out with
`curl -sI https://your.site/ | grep -i strict-transport-security`: after the
upgrade it prints nothing unless the proxy is listed (or the proxy adds the
header itself).

**What changed.** `Strict-Transport-Security` is sent when the request arrived
over HTTPS, which behind a proxy is known only from its `X-Forwarded-Proto`.
That header used to be believed from any peer. It is now believed only from a
peer in `TRUSTED_PROXIES`, the same rule `X-Forwarded-For` follows. List the
proxy (see "Behind a reverse proxy" in `INSTALL.md`), which also gives each
visitor their own address for rate limiting and sign-in lockout. `COOKIE_SECURE`
is unchanged.

### A bad `TRUSTED_PROXIES` entry stops startup

**Who is affected:** a site that sets `TRUSTED_PROXIES`. Check that every entry
is an IP address or a CIDR range; a hostname, a stray character or a prefix
longer than the address family allows (`/33` for IPv4) is now refused.

**What changed.** An entry that did not parse used to be dropped without a word,
so the proxy it was meant to name was not trusted and every visitor behind it
shared one rate-limit budget. The server now refuses to start and names the
entry. CIDR ranges are accepted, so a proxy tier whose addresses change can be
listed as its network. A site with `TRUSTED_PROXIES` unset is unaffected.

`CLIENT_IP_STORAGE` is new and defaults to `full`, which stores what was stored
before; see "Client addresses and privacy" in `INSTALL.md` for `truncated` and
`none`.

### URL aliases: every item write, in the item's language and stage

**Who is affected:** sites with a pathauto pattern for a content type whose
items are also written by a plugin, a bulk action on `/admin/content`, a
revert, or `config import`; sites whose items are not all in `en` or not all
on the live stage.

**What changed.**

- Pathauto now runs on every item create and update, not only the two edit
  forms. Items those other paths wrote before the upgrade have no alias.
  **Check:** for each type with a pattern,
  `SELECT id, title FROM item i WHERE type = '<type>' AND NOT EXISTS (SELECT 1 FROM url_alias a WHERE a.source = '/item/' || i.id)`.
  **Repair:** press *Regenerate* for the type at `/admin/config/pathauto`,
  which creates the missing aliases and leaves ones that match alone.
- A new alias is written in the item's language and on the item's stage, not
  `en` on the live stage. Resolving an address, and linking to an item, now
  prefer an alias in the reader's language and otherwise take one in any
  language, so an existing `en` alias of an item in another language keeps
  working and nothing needs rewriting.
- Deleting an item now deletes its URL aliases and every menu link to its
  `/item/{id}` path or to one of its aliases, in the same transaction; a link
  nested under one of those moves up to that link's parent. Aliases and links
  left behind by items deleted before the upgrade stay until removed at
  `/admin/structure/aliases` and `/admin/structure/menus`.

### Page builder: no inline styles, server-side validation, plugin components

**Who is affected:** sites with `trovato_page_builder` enabled and pages built
with it; anyone building the Docker image from a fork that added plugins.

**What changed.**

- The page builder's sanitizer no longer keeps a `style` attribute, and no
  standard component writes one. Three props that did are no longer rendered:
  `backgroundColor` on Hero, Call to Action and Section, `gap` on Columns, and
  the standard Hero's `backgroundImage` as a CSS background (it is now an
  `<img>` behind the content, so the picture still shows). The first two are
  replaced by declared variants: a `background` select (none, light, dark,
  brand, the classes `pb-bg--light`, `pb-bg--dark`, `pb-bg--brand`) and
  `gapSize` (default, none, small, large, the classes `pb-columns--gap-*`).
  Stored values are kept and still validate; they are hidden in the editor and
  ignored by the renderer. **Check before upgrading:** find pages that use them
  (`SELECT id, title FROM item WHERE fields::text ~ '"(backgroundColor|gap)"\s*:\s*"[^"]'`)
  and, after the upgrade, pick the nearest `background` or `gapSize` for each,
  or restyle `.pb-bg--*` in your theme.
- `/static/css/page-builder.css` is now linked on every page with page builder
  content. It was not linked before, so a theme that styled the `pb-*`
  classes itself will now get both; check those pages after upgrading.
- A page builder field is now validated on the server whenever a create or
  update changes it: every prop against its component's declared field type.
  A page whose stored layout breaks a rule (a select value that is not one of
  its options, a `javascript:` URL, a component type no enabled plugin
  declares) still renders as before, but saving a change to its layout is
  refused, naming the component and field, until the value is fixed or the
  component removed. Saves that do not touch the layout are not affected.
- Plugins can ship components. A plugin's `components/`, `templates/` and
  `static/` are read at boot; a component file that does not parse, or a
  component type two enabled plugins both declare, stops the server with an
  error naming them. Plugin changes were already restart bound; so are their
  components.
- The Docker image assembles a plugin directory only for each plugin it built
  (BL-122), and copies its `components/`, `templates/` and `static/`. A plugin
  you add to `plugins/` must also be added to the Dockerfile's build list, as
  before, or it is no longer shipped as a manifest with nothing behind it.

### Several servers can share one site; plugin changes on the admin page wait for a restart

**Who is affected:** everyone, in four small ways; anyone running, or planning
to run, more than one server, in the ways
[docs/deployment/multi-server.md](docs/deployment/multi-server.md) describes.

**What changed.**

- The server checks at startup that it can write, read back and delete a file
  in `UPLOADS_DIR`, and refuses to start, naming the directory, if it cannot.
  **Check before upgrading:** the user the server runs as can create and delete
  files in `UPLOADS_DIR` (or create the directory if it does not exist yet).
- Enabling or disabling a plugin at `/admin/plugins` now changes only its
  stored status, as `trovato plugin enable` and `disable` already did. It takes
  effect when the server restarts (every server, if more than one); the page
  says so and marks what is waiting. A script or habit that relied on the
  admin page applying a change at once now needs a restart after it.
- `trovato config import` no longer asks for a restart, because the servers'
  caches now follow a write within about 250 ms. It still asks when the import
  changed which plugins are enabled.
- The chat, assistant and AI provider rate limits count in Redis, so they are
  per site rather than per server, and a counter survives a server restart.
- New optional `PAGEFIND_OUTPUT_DIR`. Unset, the Pagefind index goes where it
  always has, `pagefind` under the first `STATIC_DIR`.

Nothing to configure for a single server.

### Config export carries plugin configuration and leaves runtime state out; plugin API 0.105

**Who is affected:** anyone who moves a site with `trovato config export` and
`config import`; a plugin that stores site configuration in its own tables;
anyone pinning the plugin API version.

**What changed.**

- A manifest may name its configuration tables:

  ```toml
  [config]
  tables = ["redirect"]
  ```

  Export writes each row as `<table>.<primary key>.yml` after the kernel's
  types, and import upserts them by primary key. The in-tree plugins declare
  `image_style`, `redirect`, `webhook`, `oauth_client`, `config_translation`
  and `locale_string`. A new `plugin_status.<name>.yml` entity records whether
  each plugin is enabled; import applies it first and runs the enabled
  plugins' migrations before writing their rows. The key is additive: a
  manifest without it declares nothing. It is part of plugin API `(0, 105)`:
  a plugin that declares `[config] tables` should declare
  `api_version = "0.105"`, which a 0.104 kernel refuses cleanly.
- `installed`, `update_status`, `update_check` and `queue_runner` are runtime
  state of one deployment. Export no longer writes them, and import ignores
  them with a warning.
- Import now prints that the server must be restarted: a running server keeps
  its cached configuration and its plugin set until then.
- A role, URL alias or plugin row whose name (or other unique key) is held by
  another id on the target, as plugin migrations seed them, takes over that row
  under the id the file names, so an export imports into another install. Role,
  stage and URL alias files' timestamps are now applied on update.
- Export skips, with a warning, a gather query no import would accept (the
  `oauth_client` and `webhook` admin lists and `scheduled_items`, which the
  plugins seed).
- `trovato_oauth2` now runs `004_add_scopes_column.sql`, which its manifest
  never listed; without the column every OAuth client lookup found nothing.
- `StageAwareConfigStorage` and `AppState::config_storage_for_stage` are gone.
  Nothing called them; configuration is not staged.

**How to find out.** Re-export once to pick up plugin configuration. An export
holds no secret (see "A config export never contains a secret" above), so the
directory can be committed.

### Errors on HTML pages: a themed page for browsers, `AppError` for scripts

Every error a page answers with is decided in one place from the request's
`Accept` header. A browser (`Accept` naming `text/html`) is shown the site's
`error.html` in the normal page wrapper, or `error--404.html` and the like if
the theme has one, and is redirected to `/user/login` when signed out. Every
other caller gets the `AppError` JSON body (`code`, `message`, `request_id`)
with the same status.

- **Themes**: to restyle errors, override `error.html` or add
  `error--{status}.html`. The context carries `status`, `error_title`,
  `message`, `home` and `home_label`.
- **Scripts calling HTML pages**: a failure that was an HTML page (or an empty
  `404`) is now JSON unless you send `Accept: text/html`. `/item/{id}` and the
  item forms answer a browser with the themed page instead of JSON.

### JSON errors are one shape: read `message`, not `error`

**Who is affected:** an API client, script or theme JavaScript that reads the
reason out of a kernel JSON error.

**What changed.** Every JSON error from a kernel route is now

```json
{"code": "not_found", "message": "Comment not found", "request_id": "..."}
```

with `details` added for a validation failure. The `{"error": ...}` bodies
(comments, categories, gathers, items, passkeys, sessions, recovery, account
deletion, CSRF and API token failures), `/api/v1`'s `{"error", "status"}`, the
rate limiter's `{"error", "retry_after"}` and the plain-text answers of the
content-lock, OAuth, image style and bearer-token routes are gone. Status codes
are unchanged, except that the passkey, session and recovery JSON endpoints
answer an anonymous caller `401` instead of redirecting it to the login form.
The rate limit still sends `Retry-After`.

A plugin's own API routes (`handler_type = "api"`) answer the same body plus
`error`, the same string as `message`, until 2.0.

**What to do.** Read `message` (and branch on `code` rather than on the
text). A client of plugin API routes needs nothing now and should move to
`message` before 2.0. Find readers with `grep -rn '\.error\b' static/ templates/`
in a theme or site.

### Anonymous JSON callers get `401`, signed-in ones `403`

**Who is affected:** an API client or script that calls kernel JSON endpoints
without signing in, or with a session or token for a user who lacks the
permission, and tells the two cases apart by status code.

**What changed.** Every JSON refusal follows one rule: `401` when nobody is
signed in (no session, or the session's account is blocked or deleted), `403`
when a signed-in user lacks the permission. The ad hoc gather endpoint
(`POST /api/gather/query`), the dead-letter queue and embed admin endpoints,
`/system/ajax`, the block editor endpoints and `POST /api/lock/break` used to
answer `403` to an anonymous caller. Browser screens are unchanged except the
translation screens, which answered `400` and now redirect to the login form or
answer `403` like every other admin screen. `/admin/config/ai/features`, which
was never reachable, is gone.

**What to do.** If a client treats `403` from those endpoints as "sign in",
make it treat `401` that way.

### Boot warns about every plugin holding `raw_sql`

**Who is affected:** an operator whose site runs a plugin with `raw_sql = true`
under `[capabilities]`, and anyone alerting on warnings in the boot log.

**What changed.** Boot logs one warning, `plugins holding raw_sql: ...`, with
the holders' names in `plugins`, and the admin plugin listing marks each holder
**raw SQL**. Nothing a plugin may do changed.

**What to do.** Nothing, unless an alert fires on any boot warning: then expect
this one while a `raw_sql` plugin is enabled. To make it go away, move the
plugin's reads to the `query` interface and its writes to `db` and `item-api`
(`docs/plugin-capabilities.md`) and drop the grant.

### `query-items` lists the request's stage only

**Who is affected:** a plugin that calls `item-api` `query-items` (or the SDK's
`host::query_items`) on a site with more than one stage.

**What changed.** `query-items` used to list items on every stage. It now lists
the request's read stages only: Live, unless the request is a plugin route
served to a viewer who reads another stage. The order is still newest change
first, with the id breaking ties. A published item on an `accessible` or
`internal` stage no longer appears in a live listing.

**What to do.** Nothing, unless a plugin relied on seeing other stages' items in
a live request, which was the defect. For listings, the new `query` host
interface (`host::query`) sorts, joins, pages and returns each row's URL.

### A translation save fires `tap_item_update`

**Who is affected:** a plugin that implements `tap_item_update`, on a site
whose editors translate content.

**What changed.** A translation saved or removed on the admin translation
screen, or through the new `item-api` translation calls, is now an edit of the
item. `tap_item_update` fires with the item, and the item cache drops it.
Before, nothing fired, so a plugin that mirrors or indexes items did not hear
about a translation.

**What to do.** Nothing, unless a `tap_item_update` handler assumes the item
row itself changed. The item it receives is the stored item; the translation
is in `item_translation`, which `host::list_translations` reads.

### Gather definitions can group filters and summarise rows

**Who is affected:** code that builds a `trovato_kernel::gather::QueryDefinition`
as a Rust struct literal, and anyone who edits a gather in the admin builder.

**What changed.** `QueryDefinition` has two new fields: `filter_groups` (for
`or` and nested groups) and `aggregation` (`group_by`, `aggregates`, `having`,
`distinct`, which are flattened into the JSON). Stored definitions and config
files without them read as before and emit the same SQL. The admin builder has
no control for either one, so it will not save a gather that has them. Its edit
form says so and turns saving off, because saving would drop them.

**What to do.** In a struct literal, add the two fields or end it with
`..Default::default()`. Change a gather that uses them in its config file, or
in the plugin that installs it.

### Follow-up sentiment classification is available and off

**Who is affected:** a site that uses the AI search assistant's follow-up
questions and wants to know whether answers help.

**What changed.** "Classify follow-up sentiment" on `/admin/config/search` sends
each follow-up question, with the answer before it, to the site's Chat provider
for a one word label (satisfied, confused, unmet) and counts the labels per day on
the search report. It is off by default and does nothing while analytics is off.

**What to do.** Nothing, to keep it off. Before switching it on: every follow-up
costs one extra provider call, and the follow-up text leaves the site for the
provider. The search endpoints, and this classifier, do not record token usage
against the AI budgets today, so watch the provider's own billing.

### Search analytics are on by default

**Who is affected:** every site. The upgrade adds two tables,
`search_query_daily` and `search_daily`, and starts counting searches.

**What is recorded.** Per UTC day: each normalized query with how often it was
searched and how often it found nothing, and the day's expansion cache hits and
misses. The query is lowercased, email addresses become `[email]` and numbers of
six or more digits (phone, account, order numbers) become `[number]`; digits
inside a word are kept. No IP address, account, session, user agent,
referrer or time finer than the day is stored. Rows older than 90 days are deleted
by cron.

**What to do.** Nothing, to keep the default. To record nothing, untick "Record
search analytics" on `/admin/config/search`; to keep fewer days, lower "Keep
analytics for (days)" there. If your privacy notice lists what the site
stores, add search queries counted per day. A site that runs its own search page
template and wants browser searches counted sends `POST /api/search/log` with
`{"query": "...", "results": n}` as `scolta.js` does.

Server searches are counted from the first request after the upgrade. Browser
searches are counted once a visitor's browser loads the new `scolta.js`; static
files are served with a one day cache lifetime, so a returning visitor's searches
may go uncounted for up to a day.

### Rebuild the Pagefind index for titles and field weights to apply

**Who is affected:** a site with the `trovato_search` plugin enabled, which builds
the static Pagefind index the search page uses in the browser.

**What changed.** The index now holds each item's title inside the indexed region
and each configured search field at the weight its `search_field_config` letter
gives it. An index built by an earlier version has neither: titles are not
searchable on their own and every field weighs the same. Nothing breaks, but
browser ranking stays as it was until the index is rebuilt.

**What to do.** Request a rebuild and let cron run it:

```sh
trovato search rebuild
curl -X POST http://localhost:3000/cron/<your cron key>
```

Editing any published item does the same on the next cron run. Search ranking
settings are new and default to the values the search template used to carry,
so there is nothing else to migrate; see `/admin/config/search`.

### The password reset link opens a page; `GET` answers JSON only when asked for it

**Who is affected:** a client (a script, an app, a test harness) that fetches
`GET /user/password-reset/{token}` and reads JSON from it. Browsers and the
`POST` endpoints are not affected: a `POST` with `Content-Type:
application/json` gets the same JSON answers it always did.

**What changed.** The link a reset mail carries now opens a set-password page,
and `GET /user/password-reset` is a page asking for an email address. `GET`
on the link answers `{"success": true, ...}` or a 400 only when the request
sends `Accept: application/json`; without it, the answer is HTML.

**How to find out, before upgrading.** Search your clients for
`password-reset/` and check each `GET` sends `Accept: application/json`. A site
whose resets are all done in a browser has nothing to do.

### Plugin mail from `tap_cron` and `tap_queue_worker` now sends

**Who is affected:** a plugin that calls `send-to-site-contacts`
(`host::mail_send_to_site_contacts`) from `tap_cron`, `tap_queue_worker` or
`tap_install`.

**What changed.** Those calls always failed with `ERR_MAIL_NOT_CONFIGURED`,
because background dispatch carried no email service, even on a site with SMTP
configured. They now send, through the same email service the kernel uses, and
each one is counted against the plugin's `mail` bucket (100 an hour by default,
`TROVATO_RATE_LIMIT_MAIL` or `rate_limit.mail` to change it), exactly as a call
from a request is.

**How to find out.** Search your plugin for `mail_send_to_site_contacts` in
code reached from those taps. A plugin that called it there and treated the
error as "mail is off" will now deliver; make sure that is what it should do,
and that a loop cannot spend the hour's bucket on mail nobody wants.

### SMTP settings stored in `/admin/config/site` are deleted; use the environment

**Who is affected:** a site whose administrator entered SMTP settings in the
"Email / SMTP" section of `/admin/config/site`.

**What changed.** Those values were never used for delivery. Mail has always
been sent with `SMTP_HOST`, `SMTP_PORT`, `SMTP_USERNAME`, `SMTP_PASSWORD`,
`SMTP_ENCRYPTION` and `SMTP_FROM_EMAIL` from the environment; the form only
stored its values, the password in clear text, in `site_config`. The form is
gone, the page now shows the effective environment configuration read only, and
migration `20261121000001_remove_site_config_smtp` deletes the six keys
(`smtp_host`, `smtp_port`, `smtp_username`, `smtp_password`,
`smtp_encryption`, `smtp_from`).

**How to find out, before upgrading.** Read back what was stored:

```sql
SELECT key, value FROM site_config WHERE key LIKE 'smtp_%';
```

No rows means nothing to do. Otherwise, if those are the settings you meant
mail to use, set them in the environment (`SMTP_HOST`, `SMTP_PORT`,
`SMTP_USERNAME`, `SMTP_PASSWORD`, `SMTP_ENCRYPTION`, `SMTP_FROM_EMAIL`) and
restart; the migration deletes the rows on upgrade. A stored password was
readable to anyone with database or backup access, so rotate it.

### File fields are indexed and promoted; uploads to 10 MB; served type is the stored type

**Who is affected:** a site with File fields; anyone who saves items through
the item API, a plugin or `config import`; a reverse proxy in front of uploads.

**What changed.** Migration `20261120100001_index_file_field_references`
records a `file_reference` row for every file id an existing item's File field
holds (read from the item type's field definitions), then promotes every
`Temporary` file that has a reference to `Permanent`. It is additive and safe to
rerun, and nothing about it needs undoing by hand, even to roll back: the rows
it adds only record references the items already held, and promoted files
simply stay.

Behaviour changes that follow: a file in a File field is now served to every
viewer of a published item that references it (before, only to its uploader
and administrators); a referenced file is promoted on every write path, so the
temporary file cleanup no longer deletes files attached through the item API, a
plugin or config import; a save that attaches a file the acting user cannot
fetch is refused with 403; uploads up to 10 MB work, and a larger one is a 413;
an upload whose filename extension disagrees with its content is refused with
415; `/files/` answers with the stored type, not one guessed from the path.

**How to find out.** Files the migration will make public:
`SELECT count(*) FROM file_managed f WHERE NOT EXISTS (SELECT 1 FROM
file_reference r WHERE r.file_id = f.id);` before and after shows how many
files gained a reference. If a proxy fronts the kernel, check its body limit on
`/file/upload` (see INSTALL.md, "Serving uploaded files").

### Plugins filter user HTML through `host::filter_text`; plugin API 0.105

**Who is affected:** a plugin that renders HTML a user wrote; anyone pinning
the plugin API version.

**What changed.** A new host interface, `text-format`, has one call,
`filter-text(text, format)` (SDK: `host::filter_text`), which runs the
kernel's own text format filter for a format the acting user may use, and
returns an error for any other, never the text unfiltered. A plugin that returns
user written HTML must filter it through this: the kernel does not filter a
plugin's output. Declare `text-format` in `host_interfaces`. The project
version moves to 0.105.0, so `KERNEL_API_VERSION` is `(0, 105)` and the bundled
manifests declare `api_version = "0.105"`. A plugin that calls `filter_text`
should declare `0.105`, which a 0.104 kernel refuses cleanly instead of failing
to link the import.

**How to find out.** `grep -rln "| safe\|text/html" plugins/*/src` lists
plugins that return HTML; check each one's user written parts.

### Form AJAX for every editor; conditional fields

**Who is affected:** a plugin implementing `tap_form_ajax`; a script or theme
calling `POST /system/ajax`; a site that wants a field shown only for some
values of another.

**What changed.** `/system/ajax` no longer requires `administer site`. It
requires an `X-CSRF-Token` header (the form prints one in `_ajax_token`, and
each response carries the next in the same header, since tokens are single
use), a form state built for the caller, and that the caller may still open
the form; otherwise 403. `tap_form_ajax` now runs with the full host API. "Add
another" on a multi value field is built by the server and works on
`/item/{id}/edit` for any editor. The old built-in `remove_{field}_{n}`
trigger and `templates/form/multi-value-item.html` are gone: clearing a value
removes it on save. A field definition may carry `settings.visible_when: {field,
equals}`; existing definitions load unchanged.

**How to find out.** `grep -rn "system/ajax\|tap_form_ajax" plugins themes`
lists callers to check for the header.

### Content and profile forms run the form taps; one form renderer

**Who is affected:** a plugin that implements `tap_form_alter`,
`tap_form_validate` or `tap_form_submit`; a theme that overrides
`templates/admin/content-form.html`, `templates/user/profile.html` or any
`templates/form/*.html`; a script that posts to `/item/add/{type}`,
`/item/{id}/edit` or `/user/profile` without loading the page.

**What changed.** The item forms (on `/item/...` and `/admin/content/...`) and
the profile form are now built as a kernel `Form` and rendered by the one form
renderer, so the three form taps fire for them, as documented in
`docs/plugin-development.md` (Forms). Before, none of them fired for any form a
route served, so a plugin's implementation of these taps starts running on
upgrade. Form ids are `item_add_{type}`, `item_edit_{type}` and
`user_profile_form`. Alterations chain in weight order. A plugin that adds a
button needing a script names a kernel asset library in `libraries` (the AI
Assist buttons use `ai_assist`); the admin content page no longer loads
`ai-assist.js` and `file-upload.js` on its own. The `/item/...` forms render
inside the site theme rather than as a bare page, and no form carries an inline
`<style>`; form styles are in `static/css/forms.css`.

`content-form.html` now prints only `form_html`; a theme override of it that
builds its own inputs must print `form_html` instead. Form element templates
read element properties directly (`element.options`, not
`element.element_type.options`). The item forms carry their CSRF token as
`_token` (was `_csrf`), and the profile form now needs `_form_build_id` too.

**How to find out.** `grep -rn "tap_form_" plugins/*/src` lists the plugins
whose form taps will start firing; `ls themes/*/templates/form
themes/*/templates/admin/content-form.html` lists overrides to review.

### Item form saves keep what the form did not show; Booleans are JSON booleans

**Who is affected:** a site whose items carry keys the edit form does not
render (plugin written keys, keys a type no longer declares, multi value
fields), a site whose Boolean fields were saved from an item form, and a
script that posts urlencoded bodies to `/item/add/{type}`, `/item/{id}/edit`
or the admin content forms without first loading the page.

**What changed.** A save from either item form now starts from the stored
fields and overwrites only the fields the form rendered, so nothing else is
erased. A checked Boolean is stored as JSON `true` and an unchecked one, when
the form showed it, as `false`; a migration rewrites the `"1"`, `"0"`, `"true"`
and `"on"` strings already stored in items for fields a type declares as
Boolean. Gather filters on a Boolean field now match items that were saved
from the admin form. Revisions are immutable history and keep the string they
were saved with, so reverting to a revision from before the upgrade stores the
string again until the item is next saved from a form. A field with a cardinality other than 1
is posted as `name[0]`, `name[1]` and stored as an array; more values than its
cardinality is a field error.

Each rendered form now saves server side state under its `_form_build_id`, and
a urlencoded submission must carry the build id of a form rendered for the same
user (and, on an edit, the same item). One that does not is refused with "This
form has expired" and nothing is saved. JSON submissions are unchanged: absent
top level keys keep their stored values, and a `fields` object replaces the
field map, with fields the user may not edit copied back.

**How to find out.** `SELECT type, count(*) FROM item WHERE fields::text ~ '"1"'
GROUP BY type` lists types that may hold Boolean strings before the upgrade; a
script posting item forms without a build id will start receiving 400s.

### Reading a stage needs `use stages`; gather totals count what the viewer can see

**Who is affected:** a site whose editors preview a stage other than Live, and
anything that reads a gather's `total` or pager for a signed-in viewer.

**What changed.** A new kernel permission, `use stages`, decides who may read a
stage other than Live: switch the session's stage at `/admin/stage/switch`, and
see it, with Live beneath it, in search, gathers (`?stage=`) and URL aliases.
No role is granted it on upgrade; administrators hold it implicitly. Before,
the switch was for administrators only, but a gather took `?stage=` from anyone.
If editors who are not administrators should preview stages, grant their role
`use stages` at `/admin/people/permissions` or in its role file. A request for
a stage without the permission is answered from Live, not refused, and a
switch to a stage that does not exist is now a 400.

A gather's `total`, `total_pages` and `has_next` now count only the rows the
viewer can see, up to the gather scan cap (`max_scan`, 1000 by default). For an
anonymous visitor nothing changes on Live; for a signed-in viewer who cannot
see some matching rows (unpublished items by others, say), the numbers go
down to what they can actually page through.

### New content lands on the default stage; stage moves follow the workflow

**Who is affected:** a site that marked a stage other than Live as the default
at `/admin/structure/stages`, a site with a `workflow.editorial` variable (the
tutorial ships one), and a plugin that calls `save-item`.

**What changed.** A create that names no stage used to land on Live whatever
the stage screen said. It now lands on the stage marked default. Find out
whether that is you before upgrading:

```sql
SELECT machine_name FROM stage_config WHERE is_default;
```

If that answers anything but `live`, new items (from the forms, the JSON API,
`save-item` and MCP) will start arriving there, and will not be public until
they are moved to Live.

The `workflow.editorial` variable is now enforced. A user moves an item from one
stage to another only when a transition names exactly that pair with a
permission they hold; with no workflow, only administrators move items.
`config import` now refuses a workflow transition that names a stage or a
permission it cannot find. The tutorial's file named `publish conferences`, a
permission the Part 5 plugin declares, and would be refused before that plugin
is enabled; it now names the kernel's `publish content`, which the tutorial's
publisher role holds. If your site copied the tutorial's file, check each
`permission:` against what your roles hold.

`save-item` now honours a `stage` machine name it used to ignore; a plugin that
sends one will see its writes moved, or refused with `ERR_ITEM_ACCESS_DENIED`.

An item whose stage row is missing (a `stage_config` row deleted by hand) is now
denied to everyone but administrators, where it was treated as visible.

### Login and registration admit their stated counts; rate limits by role

**Who is affected:** a site that tuned `login` or `register`
(`TROVATO_RATE_LIMIT_LOGIN`, `TROVATO_RATE_LIMIT_REGISTER`, or the
`rate_limit.login` / `rate_limit.register` site configuration keys) to what it
saw in practice, and a site that wants different limits for different roles.

**What changed.** Each sign-in and registration attempt used to be counted twice
against the same per-address budget, once by the rate-limit middleware and again
by the handler, so the configured count admitted about half as many attempts as
it said (`register`, 3 an hour, admitted one). Each attempt is now counted once,
so the stated count is what an address gets: twice what it effectively allowed
before. If you raised either count to compensate, lower it again.

New keys, nothing to do unless you want them: a bucket can give a role its own
count, `TROVATO_RATE_LIMIT_<BUCKET>__<ROLE>` or `rate_limit.<bucket>.<role>`
(the role's name lower-cased, other characters as underscores, so
`anonymous_user`, `authenticated_user`). An anonymous request gets the
`anonymous_user` count per address; a signed-in request gets the most generous
count among its user's roles per user. With no role keys set, every limit is what
it was. See "Rate Limits" in `INSTALL.md`.

### List every proxy hop in `TRUSTED_PROXIES`

**Who is affected:** a site behind more than one proxy (for example a CDN in
front of a load balancer) that sets `TRUSTED_PROXIES`. Find out by checking how
many proxies a request passes through before it reaches Trovato, and whether
`TRUSTED_PROXIES` names each of them.

**What changed.** The client address is now read from the right of
`X-Forwarded-For`: the first entry that is not a trusted proxy is the client.
The leftmost entry was used before, and a client can write whatever it likes
there. If only the proxy nearest Trovato is listed, the client address now
resolves to the next proxy out, and every visitor behind that proxy shares one
rate-limit bucket and one login lockout counter. List every proxy hop's address
in `TRUSTED_PROXIES`. A site behind a single proxy needs no change.

Related changes that need nothing from an operator:
- The login lockout now counts five failures per username and client address,
  plus fifty per username across all addresses.
- Password reset requests have their own limits: five per client address per
  fifteen minutes, and three mails per destination address per hour, the second
  overridable as `TROVATO_RATE_LIMIT_RESET_MAIL`.

### API token requests no longer receive a session cookie

**Who is affected:** any client that authenticates with an API token
(`Authorization: Bearer <token>`) and then relied on the session cookie the
response set, sending the cookie instead of the token on later requests. Find
out by checking whether the client stores cookies from API responses and sends
requests without the `Authorization` header afterwards.

**What changed.** A token request is now stateless. It is authenticated for that
request only: the response carries no `Set-Cookie`, nothing is stored in Redis,
and nothing is added to the user's list of signed-in devices. A client must send
its token on every request. A session the old behaviour created stays valid
until it idles out (24 hours without use), but no new ones are created; such a
session appears on its user's sessions page and can be ended there.

Two related changes need nothing from an operator: revoking a token takes effect
on the next request instead of up to a minute later, and a token-authenticated
write no longer needs a CSRF token.

### `item-api` acts as the requesting user, and needs a capability in the background

**Who is affected:** a plugin that imports the `item-api` interface —
`get-item`, `save-item`, `delete-item`, `query-items`. No in-tree plugin does;
the SDK has no binding for it, so this is plugins that hand-roll the imports,
which in practice means Argus and Netgrasp. Find out with
`wasm-tools print <plugin>.wasm | grep item-api`, or look for `item-api` in the
plugin's import section.

**What changed.** These four functions decided nothing. They called the `Item`
model directly and used the requesting user only as an author id, so a plugin
handling an anonymous visitor's request could read unpublished items and
restricted fields through it, and rewrite or delete any item by id.

They are decided as the requesting user now. A request-scoped call — any user
that is not the background principal, anonymous included — gets that user's own
answer: `get-item` requires `view` and drops fields the user may not see,
`query-items` returns only what the user may view, `save-item` requires `edit`
on an update and `create {type} content` on a create, and `delete-item`
requires `delete`. A denied read is indistinguishable from a missing item and
writes `null`, exactly as a missing id does. A denied write returns
`ERR_ITEM_ACCESS_DENIED` (-60).

Writes now go through the item service as well; see the next entry.

**Background contexts need a capability.** Cron and the queue worker run under
the kernel-internal background principal, which has no identity and no
permissions, so there is no user whose authority an `item-api` call could act
with. A plugin that calls these functions from `tap_cron` or `tap_queue_worker`
must declare the new manifest capability:

```toml
[capabilities]
item_background = true
```

With it, a background call behaves as it did before, with kernel authority.
Without it, every `item-api` function returns `ERR_ITEM_BACKGROUND_DENIED`
(-61). This is the same declared, auditable manifest plane `ai_background`
already uses, and for the same reason.

**What to do.** If your plugin writes items from a request path on a user's
behalf, check that the user it is acting for actually has the rights you were
relying on the kernel not to check. If it touches items from cron or the queue
worker, add `item_background = true` before you upgrade, or those jobs start
failing on the first run.

### A plugin's `save-item` and `delete-item` fire the item taps

**Who is affected:** a plugin that writes items through `item-api` (`save-item`,
`delete-item`), and a plugin that implements `tap_item_presave`,
`tap_item_insert`, `tap_item_update`, `tap_item_update_index` or
`tap_item_delete`. Find out with `wasm-tools print <plugin>.wasm | grep -E
'item-api|tap_item_'`.

**What changed.** A plugin's item write is now the same write a person makes:
it goes through the kernel's item service, so the item write taps fire on the
other plugins, the field and publish gates apply, a revision is recorded and the
item cache is refreshed at once instead of after `CACHE_TTL_ITEMS`. Three
consequences a plugin can see:

- A write that changes a field the acting user may not edit, or changes whether
  an item is published without `publish content`, is refused with
  `ERR_ITEM_ACCESS_DENIED` (-60). It used to be written.
- `delete-item` on an id that names no item returns `ERR_ITEM_NOT_FOUND` (-62)
  instead of `0`.
- A tap that writes items while handling an item write no longer runs alone: its
  write fires the taps of every plugin not already handling one around it, and a
  write nested four write taps deep is refused with `ERR_ITEM_WRITE_DEPTH` (-63).

`save-item` now also takes `language` on a create, which must be one of the
site's languages.

**What to do.** A plugin that implements an item write tap and writes items
from it should check it does not depend on its own write being invisible to the
other plugins. A plugin that treated `delete-item`'s `0` as "gone or never
there" should accept -62 as the second half of that. The SDK now binds all four
functions (`trovato_sdk::host::get_item`, `save_item`, `delete_item`,
`query_items`); hand-written `item-api` imports keep working.

### A plugin with an import the kernel does not provide fails to load

**Who is affected:** a plugin whose module imports a function the kernel does
not provide: a WASI function other than `fd_write`, `random_get`,
`environ_get`, `environ_sizes_get`, `proc_exit` and `clock_time_get`, or a
function missing from a host interface it declares. Find out by looking for a
`cannot be linked` error naming the plugin in the startup log.

**What changed.** Such a plugin used to load and report success, then fail every
tap at dispatch with `unknown import`. It now fails to load, with a message
naming the import, and the rest of the site starts without it. A plugin built
with Rust after 1.96 imports `clock_time_get`, which the kernel now provides,
so those plugins load and run.

**What to do.** Nothing, unless the startup log names one of your plugins; that
plugin was already failing on every request.

### A plugin call now has a wall clock ceiling

**Who is affected:** any site; in practice only a plugin that makes many slow
host calls in one invocation.

**What changed.** Guest CPU was already bounded by epoch interruption, and the
deadline callback extended that budget by however long a call had spent parked
inside host functions, so that waiting on an AI provider or a feed fetch was
not billed as computing. The extension had no ceiling, so a guest looping over
slow host calls was never interrupted and could hold a request open
indefinitely.

Total elapsed time per call is now bounded too, separately from CPU: 120
seconds for a request-scoped call and 900 seconds for a background one, both
far above the epoch budgets they sit beside, and both overridable with
`PLUGIN_REQUEST_WALLCLOCK_SECS` and `PLUGIN_BACKGROUND_WALLCLOCK_SECS`. A call
stopped by this bound is logged distinctly from one that exhausted its CPU, so
the two are separable.

### Plugin raw SQL is parsed, and some tables are off limits to every plugin

**Who is affected:** a site running a plugin that declares `raw_sql = true` or
names a kernel table in `db_tables`. Find out with
`SELECT name FROM plugin_status WHERE status = 1;` and read those plugins'
`.info.toml` files; a site running only the shipped plugins is affected in
exactly one place, described below.

**What changed.** Two things, both narrowing what a plugin's database access
reaches.

A protected list now sits under the structured table allowlist and is checked
before it, whatever a plugin's manifest or migrations say: `users`,
`user_roles`, `roles`, `role_permissions`, `plugin_permission`, `api_tokens`,
`password_reset_tokens`, `email_verification_tokens`, `recovery_codes`,
`recovery_email_challenges`, `webauthn_credentials`, `security_audit_log`,
`site_config`, `plugin_status`, `plugin_migration`, `_sqlx_migrations`,
`form_state_cache`, `user_tenant`, `oauth_client` and `webhook`. A call to one
of these is refused with the same `table-not-declared` ABI code an undeclared
table has always returned; the host log says `table-protected` so the two are
separable. Raw SQL is checked against the same list, which it never was before.

And raw statements are parsed rather than scanned for their first keyword.
`query-raw` takes a read and nothing else, and runs in a transaction the server
opens `READ ONLY`. `execute-raw` takes one INSERT, UPDATE or DELETE and nothing
else — narrower than before by `SET`, `RESET`, `DO`, `CALL`, `COPY`, `LOCK`,
`COMMENT`, transaction control, `VACUUM`, `REFRESH` and `DISCARD`. A statement
that does not parse is refused.

**`site_config` deserves its own line.** It holds the SMTP password. The
configuration form writes whatever an administrator types into the
`smtp_password` key, in the clear, unless they used the `env:` indirection, so
a plugin reading the table was reading a credential. If you have ever typed an
SMTP password into `/admin/config` rather than setting `SMTP_PASSWORD` in the
environment, that password is sitting in your database in plain text today;
protecting the table stops plugins reading it but does not remove it. Move it
to the environment and re-save the form.

**What to do.** Nothing, for the shipped plugins. Every raw statement they send
is pinned in a kernel test and still runs, with one exception: `trovato_ai`'s
field-rules read from `site_config` is refused now. That read was already
failing for its own reason — it filters on a column named `name` and the column
is `key` — so no behaviour a site relies on changes; the plugin logs the error
code and returns no rules, as it did before.

For a plugin of your own: if it reads a protected table through raw SQL, it
stops getting rows. If it uses `execute-raw` for anything but one row change,
it stops. Neither is recoverable by a manifest change, which is the point —
raw SQL remains a declared trust grant, but the grant no longer carries the
ability to write through the read path, run DDL through the write path, or
change the session every later kernel query on that pooled connection runs
under.

### The image no longer ships the `argus` plugin

**Who is affected:** a site that runs Argus from the published image, which is
what the old `argus` compose profile in this repository did. Find out with
`SELECT status FROM plugin_status WHERE name = 'argus';`: no row, or a status
of 0, means this is not you.

**What changed.** Argus moved to its own repository, `jeremyandrews/argus`. An
image built after this change has no `plugins/argus`, so a site with it enabled
starts without it: its routes, cron work and queue jobs stop, and its tables and
data stay exactly where they are.

**What to do.** Install it from its repository as an overlay: append its
plugin directory to `PLUGINS_DIR`, or use that repository's own
`docker-compose.yml`, which runs this kernel's published image unmodified. It is
the same plugin with the same migration files, so migrations the site has
already applied are not run again.

### Search asks for `search content`, AI search for `use ai`; both granted on upgrade

**Who is affected:** a site that wants to withhold search, or AI search, from
some roles, and anyone who keeps roles in `role.*.yml` config sets.

**What changed.** `/search` and `/api/v1/search` had no permission of their
own, and the AI search endpoints (`/api/v1/search/expand`, `/summarize` and
`/followup`) had none either. Search now asks for `search content`, and the AI
search endpoints for `use ai`. Two migrations grant them once, so no site loses
either on upgrade: `search content` to every role holding `access content`
(`20261127160001_grant_search_content.sql`), then `use ai` to every role holding
`search content` (`20261130000001_grant_use_ai_to_searchers.sql`). In a default
install that is the anonymous and the authenticated role, so anonymous visitors
keep spending provider tokens on AI search as they did before. `use ai` alone
reaches nothing else: the chatbot, the writing assistant and the AI Assistant
also ask for their own permission. Neither grant is a rule: a role granted
`access content` from now on gets exactly that.

**How to find out.** After upgrading, `SELECT role_id, permission FROM
role_permissions WHERE permission IN ('search content', 'use ai')` lists who
holds them. Revoke `use ai` from the anonymous role on the permission grid if
anonymous visitors should not reach the AI provider. A `role.*.yml` kept in a
config set from before the upgrade does not name either permission: add them
where they belong before importing it.

### Content type field definitions are repaired on upgrade; search vectors are rebuilt

**Who is affected:** a site with plugin-declared content types, or a content
type that was given the same field more than once; a large site, for the time
the upgrade's migrations take.

**What changed.**

- `20260925000001_normalize_item_type_settings.sql` rewrites every
  `item_type.settings` stored as a bare array of field definitions, which
  plugin registration wrote, into the `{"fields": [...]}` object every reader
  expects, and resets any value that is not an object to `{}`. Plugin-declared
  types, which loaded with no fields in the admin forms, get their fields back,
  including types whose plugin is disabled.
- `20261006000001_dedupe_item_type_fields.sql` drops repeated definitions of a
  field name from a type's field list, keeping the first, which is the one the
  type has been running with. No item data is touched.
- `20261125000001_search_covers_text_fields_and_comments.sql` recomputes the
  search vector of every item, now covering every text field and every
  published comment. It runs inside the migration, so on a site with many items
  the upgrade's migration step takes correspondingly longer.

**How to find out.** `SELECT type FROM item_type WHERE jsonb_typeof(settings)
<> 'object'` before upgrading lists the types the first migration rewrites.
Nothing needs doing afterwards.

## v0.104.0 — 2026-09-24

Four queue and cron changes alter what a running site does with work it has
already claimed. None of them needs a migration, and none needs a configuration
change before you upgrade. Read the first two if you run plugin queues.

### A queue now drains at the width it declared, not at its plugin's widest

**Who is affected:** a site running a plugin that declares more than one queue
in `tap_queue_info` with different `concurrency` values. A plugin with a single
queue, or with the same width on all of them, sees no change.

**What changed.** The kernel read the **maximum** `concurrency` across a
plugin's queues, once per plugin, and applied it to a claim that named no queue.
A plugin declaring `analyze: 4, cluster: 1, summarize: 1` ran all three four
wide, out of four slots they shared. Each queue now claims within itself and
drains at its own declared width, still clamped to `QUEUE_CONCURRENCY_CAP`. A
queue holding rows the plugin never declared drains at width 1.

**What you will notice.** Throughput moves on both sides. A queue that was
inheriting a larger sibling's width slows to the width it asked for, and a queue
that was starving behind a sibling's stuck jobs now drains alongside them. If
you tuned a plugin's declarations while the maximum was the only number that
mattered, those declarations now mean what they say.

**What to do.** Nothing, unless a queue you relied on running wide was only
running wide by inheritance. `CronService::resolved_queue_widths` reports the
width the drain will honor for each queue, which is the answer that did not
exist before.

### Queue rows that have spent their attempts are retired on the first drain

**Who is affected:** a site whose `plugin_queue` table holds rows that were
claimed, passed `max_attempts`, and were never given a terminal outcome. If the
table has none, nothing happens.

**What changed.** `claim_batch` selected on `status`, `next_attempt_at` and
`locked_until` with no `attempts < max_attempts` term, so a row whose claimer
died after the bound was handed back to a worker forever, `attempts` climbing
past its own limit. The bound is now part of the eligibility predicate, and a
reaper at the head of every drain retires rows that are claimed, past the bound,
and past their lease.

**What you will notice.** On the first drain after the upgrade, those rows move
to dead with a `dead_reason` saying the claim lease expired with no terminal
outcome recorded. They are rows that were already past their limit; what changes
is that they now have an ending, and stop taking a worker slot on every cycle.

**What to do.** Count them first if you want to know the size of it:

```sql
SELECT plugin, queue, count(*)
FROM plugin_queue
WHERE status = 'claimed'
  AND attempts >= max_attempts
  AND locked_until < now()
GROUP BY plugin, queue;
```

Crash recovery is unchanged: a job with attempts still on it whose claimer died
is reclaimed exactly as before.

### A job that burns its whole CPU budget is dead-lettered on the first occurrence

**Who is affected:** a site with a plugin queue job that runs the background tap
epoch budget (`PLUGIN_BACKGROUND_TAP_DEADLINE_SECS`, default 150) to exhaustion.

**What changed.** Such a job was recorded as an ordinary failed attempt and
rescheduled, and the retry got the same budget to burn against the same wall. It
is now dead-lettered at once, whatever `attempts` says, with a reason naming the
budget.

The counterpart matters as much: the budget now counts only what the guest
executed. Time parked in a host call — an AI request, a feed fetch — no longer
counts against it, so a job that is merely waiting on a slow provider is not cut
off at all. The old wall-clock reckoning could not tell the two apart, and a
single slow response was enough to lose a job on its first attempt.

**What to do.** Nothing, unless you were relying on retries to carry a job that
genuinely computes past the budget. Raise `PLUGIN_BACKGROUND_TAP_DEADLINE_SECS`
for that deployment if so; it is settable per service, and its default is
unchanged.

### A cron run outlives the client that triggered it

**Who is affected:** a site that pokes `/cron` from a scheduler with a timeout
shorter than a run — the usual `curl -m 30` in a crontab.

**What changed.** The handler awaited the run inline, so a client hanging up
dropped the whole run mid-await: claimed rows were left with their tasks aborted
where they stood, the cron lock was never released, and a leaked heartbeat kept
renewing it until the process restarted. The route now runs cron on a task of
its own and awaits that, so a disconnect cancels only the waiting.

**What you will notice.** Your poker's timeout stops meaning what it used to
mean. `curl -m 30` still returns a timeout on a run that takes longer, but the
run now finishes, releases its lock and completes its queue bookkeeping instead
of dying there. A timeout from the poker is no longer evidence that the run
failed.

**What to do.** Nothing is required. If you alert on the poker's exit status,
that alert now reports "the run took longer than 30 seconds" rather than "the
run died", and should be read, or re-tuned, accordingly.

## v0.103.0 — 2026-09-21

### `/admin` takes a new `access administration pages` permission

**Who is affected:** a site that has delegated an admin screen to a role — one
holding `administer comments`, say — and wants that role to use the dashboard.
A site whose only administrators are superusers or roles holding `administer
site` needs to do nothing: the migration below covers it.

**What changed.** Every admin screen has its own permission, and until now
`/admin` itself took `administer site`. So a delegated role could reach the
screen it was given by typing the address, and got 403 on the dashboard that
would have linked to it. The delegation worked everywhere except at the front
door.

`/admin` now takes `access administration pages`. It is admission to the
administration section and confers no authority inside it: every screen still
asks for its own permission, and the dashboard shows only the links the viewer
may actually open.

**The migration.** `access administration pages` is granted once to every role
that already holds `administer site`, so no existing site loses its dashboard.
That is the only automatic grant. It is a one-time correction for a permission
that was split in two, not a rule: `administer site` does not imply admission
afterwards, and a role granted `administer site` from now on gets exactly that.

**What to do.** If you want a delegated role in the administration section, add
`access administration pages` to it, at `/admin/people/permissions` or in its
`role.*.yml`. This is new capability, not a regression: before this permission
existed there was no way to give that role the dashboard at all.

Superusers are unaffected.

### `administer site` no longer makes its holder a site administrator

**Who is affected:** a site that granted the `administer site` permission to a
role and relied on it as a blanket pass. If no role holds `administer site`,
nothing here applies to you.

**What changed.** The kernel had two notions of administrator that did not
agree. `require_admin` and `require_permission` read the `users.is_admin`
column, the superuser flag. The plugin-facing `UserContext::is_admin()` read
something else entirely: whether the permission list contained the string
`administer site`. So a role granted `administer site` was an administrator to
every check keyed on the context — the item routes among them — while still
being refused by `require_permission` on the admin screens themselves.

There is now one notion. The `users.is_admin` column travels on the request
context as itself, and `administer site` is an ordinary permission with no
structural meaning. It still opens the structure and configuration screens that
0.102 gated on it, and it no longer opens anything else.

**What you will notice.** A role holding `administer site` loses the implicit
pass it had on checks that ask for a *different* permission. The concrete case
is content: `/item/add/{type}` asks for `create {type} content`, and a role
whose only grant was `administer site` used to pass that check and will now be
refused. The same applies to the other context-based checks — item and field
visibility, menu entries, gather results, file serving, the AI assistant's
scope gate.

**What to do.** Grant those roles the permissions they actually need. This lists
every role holding `administer site` and how many users are in it, so you can
see whom it affects before you upgrade:

```sql
SELECT r.name AS role,
       count(ur.user_id) AS users
FROM roles r
JOIN role_permissions rp ON rp.role_id = r.id
LEFT JOIN user_roles ur ON ur.role_id = r.id
WHERE rp.permission = 'administer site'
GROUP BY r.name
ORDER BY users DESC, r.name;
```

For each role the query returns, decide what it was really using the blanket
pass for and grant that: the per-type `create {type} content`, `edit any
content`, `access files`, and so on. `/admin/people/permissions` is the screen;
`role.*.yml` is the file.

A user carrying the `users.is_admin` column is unaffected — they still hold
everything, and they now hold it on the plugin side too, which they did not
before. The superuser column remains non-delegable: it cannot be granted to a
role, and only a superuser may set or clear it.

**The other direction, which costs you nothing.** A plugin asking
`current-user-has-permission` now gets the effective answer, so a superuser is
no longer refused by a plugin's own check. Before, the context builder replaced
a superuser's real permissions with the `administer site` marker, so a plugin's
check saw the marker and nothing else: an administrator could open a plugin's
screen through the kernel's gate and have every action on it refuse them. A
plugin that wrote its own administrator special case can drop it; one that did
not now works for administrators without changes.

### External identity providers

Enable `trovato_oidc_login` to offer external login alongside local sign in.
The plugin creates its identity link table when enabled. Each provider starts
disabled and email linking requires an explicit trust setting. Client secrets
are resolved from the server environment. Set `COOKIE_SAME_SITE=lax` for the
return from the provider. See [External login](docs/external-login.md).
