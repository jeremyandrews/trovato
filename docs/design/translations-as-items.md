# Translations as items

Status: design and part plan (BG167). T1 to T5 and T10 are done, and T11 for
content, media, tiles and menu links; each other part in
[the part plan](#part-plan) becomes its own pull request. It builds on
[everything-is-an-item.md](everything-is-an-item.md) (kinds, row effects, the
Kind access step), [media-tiles-menus-as-items.md](media-tiles-menus-as-items.md)
(addresses on revisions) and [stage-workflow.md](stage-workflow.md) (stage
revisions, review, undo). Until the parts land, those documents describe the
code and this one describes the target.

A translation was one row that every save overwrote. The words that were there
before were gone. It also had no draft, no review, no place on a stage and no
address that belongs to it. An item has all of these. So a translation is an
item since T3: a small one, that holds the words of one other item in one
language. The drafts, the review, the place on a stage and the address are the
parts after it.

The first thing people get from it is **go back**: a saved translation can be
put back to an earlier version, in one language, for every kind of item that
can be translated.

## Contents

1. [Principles](#principles)
2. [Where `main` stood](#where-main-stood)
3. [Inventory](#inventory)
4. [Survey](#survey)
5. [The translation item](#the-translation-item)
6. [The two shapes we rejected](#the-two-shapes-we-rejected)
7. [Worked examples](#worked-examples)
8. [Who may do what](#who-may-do-what)
9. [Speed, measured](#speed-measured)
10. [Cost at scale](#cost-at-scale)
11. [Plugin API compatibility](#plugin-api-compatibility)
12. [Upgrades](#upgrades)
13. [Planned work checked for waste](#planned-work-checked-for-waste)
14. [Part plan](#part-plan)
15. [Where each requirement is answered](#where-each-requirement-is-answered)
16. [What each part leaves for the next](#what-each-part-leaves-for-the-next)

## Principles

1. **Each translation is an item**, of its own kind, attached to the item it
   translates. This was decided before this document; what follows is how.
2. **No throwaway work.** No part builds a table, a screen or a file format
   that a later part removes. Work that could only be done that way is merged
   with the part that would have removed it.
   [A table below](#what-each-part-leaves-for-the-next) holds the plan to it.
3. **One mechanism for every kind of item.** Content, media, tiles, menu
   links, tags and profiles are translated by the same code. Nothing here is
   for one site or one type.
4. **No words are lost**: not by a save, an import, a publish, a removal or
   the upgrade. Only a person who asks for a permanent deletion deletes words.
5. **A fact that is the same in every language is stored once**, on the item
   that is translated. A price or a photo is never copied into a translation.

In this document **the original** is the item that is translated, and **a
translation** is the item that holds its words in another language.

## Where `main` stood

What this section and the inventory describe is `main` before T3. Since T3 every
translation is an item, `item_translation` is a view, and `ItemService::write_translation`
writes them; the column "Becomes" says what each place did about it.

Checked against commit `60e61e14`.

- A translation is a row of `item_translation`, keyed by item and language,
  with `title`, `fields`, `created`, `changed`, `tenant_id` and
  `machine_draft`. The plugin `trovato_content_translation` creates the table;
  the kernel reads and writes it. It has no foreign key to `item`.
- `ItemService::save_translation` overwrites the row.
- In a stage, a translation of a Live item is refused. A translation of an
  item that is new on that stage is allowed. Publishing leaves translations
  where they are.
- A translation has no moderation state. On a moderated type, a translation is
  public as soon as it is saved.
- A translation's address is a `url_alias` row of its language, outside any
  revision.

Reading the code for this document found six more facts the design answers:

- **Deleting an item leaves its translations behind.** Nothing refers to the
  item, so nothing removes them. An erased account's items are deleted and
  their translated words stay in the database.
- **Config import overwrote an item's words without keeping a version**,
  unless the item's type is moderated. The current revision was left as it was,
  so the history showed words that were not the ones on the page. A stage that
  held a change to that item saw no conflict, because conflicts compare
  revision ids, and its publish overwrote what was imported. **Changed by T1**:
  an import writes a version for every item it creates or changes, and a
  migration gave one to every item whose words had none.
- `trovato domain rewrite-links` does not rewrite links inside translations.
- Search reads the original's words only.
- A translation's title is `TEXT`; an item's title is at most 255 characters.
- A translation's language need not be a language of the site; an item's must.

## Inventory

### Readers and writers of `item_translation`

`git grep -n item_translation origin/main -- crates plugins` prints 197 lines;
113 of them are outside `/tests/` directories, in the 34 files below. "Becomes"
names the part that changes it.

| File | What it does with the table | Becomes |
|---|---|---|
| `crates/kernel-test-common/src/lib.rs` | comments of the test fixture | T3: the comments |
| `crates/kernel/migrations/20261224000102_retire_item_copies.sql` | moved stage copies' translations to `stage_retired_copy_translation` | never edited; T6 reads its result |
| `crates/kernel/migrations/20261231160935_incompatible_drop_file_reference.sql` | the same, for copies found later | never edited; T6 reads its result |
| `crates/kernel/src/cache/generation.rs` | a config write of the table drops cached items | T3: names the item table |
| `crates/kernel/src/config_storage/direct.rs` | config export and import: load, list, save, delete | T2: through the one door; T3: same file format |
| `crates/kernel/src/config_storage/mod.rs` | names the entity and its order in an import | stays |
| `crates/kernel/src/config_storage/yaml.rs` | the file name `item_translation.<item>.<language>.yml` | stays |
| `crates/kernel/src/content/item_service.rs` | load, save, delete, list, machine draft, titles for menus, languages of an item, copy when an item is cloned | T2: the one door; T3: items behind it |
| `crates/kernel/src/gather/gather_service.rs` | a gather over a plugin's records may not join it | stays |
| `crates/kernel/src/gather/joinable.rs` | the columns a gather may join | stays (the view has them) |
| `crates/kernel/src/gather/query_builder.rs` | `LEFT JOIN` for a listing in another language | T3: joins `item` |
| `crates/kernel/src/gather/tag_cursor.rs` | a unit test of that join | T3: the expected SQL |
| `crates/kernel/src/gather/types.rs` | a comment | T3: the comment |
| `crates/kernel/src/generate/demo.rs` | writes demo translations | T2: through the one door |
| `crates/kernel/src/host/db.rs` | recognises a write of the table by its row version (`xmin`) | T3: removed for this table; the view refuses writes |
| `crates/kernel/src/host/item.rs` | `list-translations`, `save-translation`, `delete-translation` | stays; calls the one door |
| `crates/kernel/src/host/query.rs` | a table a plugin's query may read as content | stays (the view) |
| `crates/kernel/src/models/item.rs` | title search and language filter of the admin content list | T3: reads `item` |
| `crates/kernel/src/models/url_alias.rs` | titles in breadcrumbs | T3: reads `item` |
| `crates/kernel/src/routes/admin_translation.rs` | the translate screens | T4, T5, T6 add to them |
| `crates/kernel/src/routes/gather.rs` | asks for the join when the page's language is not the default | stays |
| `crates/kernel/src/routes/helpers.rs` | the languages of a page, and the overlay of words on an item | T2: the one merge function; T3: its rules |
| `crates/kernel/src/routes/sitemap_items.rs` | the languages of each entry | T3: reads `item` |
| `crates/kernel/src/stage/undo.rs` | keeps the rows of a deleted item in the undo record | T3: keeps the items and versions |
| `crates/kernel/src/tenant_scope.rs`, `crates/kernel/src/tenant_scope/inventory.rs` | the table is one site's data | T3: a view over `item` |
| `crates/plugin-sdk/src/host.rs`, `crates/plugin-sdk/src/host_errors.rs` | documentation of the three host functions | T3: the wording |
| `plugins/test_site_queries/src/lib.rs` | a test plugin that reads it | stays (the view) |
| `plugins/trovato_content_translation/migrations/` 001 to 004 | create the table | T3: do nothing where the kernel owns it |
| `plugins/trovato_content_translation/trovato_content_translation.info.toml` | owns the table | T3: gives up ownership |

Four more places read translations through `ItemService` and never name the
table: `routes/admin_content.rs`, the menus (`translated_titles_for`), the
item page (`routes/item.rs`) and `templates/admin/content-translate-edit.html`.

### Every place that inserts an `item_revision`

Outside tests. A translation is written by the item paths here and by nothing
else.

| Place | When | With translations as items |
|---|---|---|
| `models/item.rs` (four statements) | create, save, draft of a moderated item, save in a stage | used as they are |
| `content/media.rs` (two) | media upload and file replacement | never for a translation |
| `content/comment_kind.rs`, `models/comment.rs` (two) | comments | never for a translation |
| `config_storage/direct.rs` | config import, every type since T1 | T3: a translation, by the item path |
| `import/item.rs` (three) | `trovato import` | stays; T10: `import/translation.rs` writes a language, through the one door |
| `generate.rs` (three), `generate/demo.rs` | generated content | T3: demo translations get a version |
| `services/domain_rewrite.rs` | `domain rewrite-links` | T3: includes translations |
| `stage/undo.rs` (two) | the undo of a publish, and a deleted item put back | T3: also for its translations |
| `kernel-test-common/src/lib.rs` | the test fixture | unchanged |
| migrations `20261224000102`, `20261231045156`, `20261231160935` (three), `20261231185516` | past moves | never edited |

`telemetry/fingerprint.rs` also contains the words, as a test of how a
statement is named; it writes nothing.

### Statements that would show a translation as an extra page

Every listing that says `kind = 0` is already safe. These say "not a comment"
(`kind <> 1`) and would count or list translations:

| Statement | With translations |
|---|---|
| `config_storage/direct.rs` item export | leaves them out (they have their own file) |
| `cron/pagefind.rs` (two) | leaves them out; T9 adds a page for each language |
| `cron/tasks.rs`, `routes/admin_reports.rs` (two), accessibility scan and report | leaves them out; images belong to the original |
| `models/item.rs` (two), `routes/admin_dashboard.rs` (two), `routes/admin_nav.rs` | leaves them out: an author's items, drafts, counts |
| `services/anonymous_release.rs` | leaves them out: they go with their original |
| `services/user_erasure.rs` (three) | keeps them, see [erasure](#deleting-things) |
| `services/data_export.rs`, `routes/user_data_export.rs` | **includes** them: words a person wrote |
| `services/domain_rewrite.rs` (three) | **includes** them |
| `import/comment.rs`, `content/comment_kind.rs` | refuse a translation as the thing commented on |
| `access/files.rs` | **includes** them: a file linked in translated text is used. A published translation opens a file to who may view its original, judged on the original's row; one that is removed opens nothing, and neither does a value the page does not show, of a field that is the same in every language now (`translation_shows`). The count of public uses leaves them out |
| `stage/execute.rs` | no change in this one, which only maps a comment's status; its snapshot of a stage's items takes translations with their original |
| triggers `item_search_index_queue_*`, `vote_purge_target` | leave them out until T9 |

`aggregate/mod.rs` read every row with a `host_id` as a comment. It says
`kind = 1` since the first part of T3.

To keep this from being found one at a time again, T2 added
`content::kind::standalone_predicate()` (`kind NOT IN (1, 7, 8)`, "an item that
stands on its own", which a menu link does not either) beside `listable_predicate()`, and
`not_comment_predicate()` (`kind <> 1`) for the rows above that include
translations. `translation_guard_test.rs` fails on either written by hand in the
source of a crate or a plugin, or in a new migration.

One place is outside the test's reach, because it compares the name of a kind
and not its code: the filter of the exported types in
`config_storage/direct.rs`. Since the first part of T3 it asks
`content::kind::is_kernels_own`, which names the types of a comment, a menu link
and a translation.

## Survey

Read in December 2026. "Not found" means the documentation read does not say.

| System | A translation is | Go back in one language | One language published alone | Address per language | Facts shared by languages |
|---|---|---|---|---|---|
| WordPress with Polylang or WPML | a separate post, linked | yes, by the post's own revisions | yes | yes | copied, and kept equal by an optional synchronisation |
| Wagtail | a separate page, linked by `translation_key` | as for any page (not stated for translations) | yes, the stated reason for the design | yes, a page has its own slug | copied at creation; `wagtail-localize` synchronises |
| Contentful | values per locale in one entry | not found; a version is the whole entry | yes, with limits (default first, by plan) | a field like any other | a field that is not localized |
| Strapi 5 | a record per locale of one document | yes, but a shared field is restored in all | yes | a field like any other | one edit changes every locale |
| Payload | values per locale in one document | not found; a version is the whole document | experimental | a field like any other | a field that is not localized |

Drupal 11 keeps every language in the one revision of its item, with a status
and an address for each language. It can go back in one language, and then asks
about the values that are shared. It has one line of drafts for all languages,
and refuses a change to a shared value in a translation's draft.

Sources:

- **Drupal**: <https://classic.drupal.org/docs/drupal-apis/entity-api/entity-translation-api>; going back in one language, <https://classic.drupal.org/node/2942013>; one line of drafts, <https://classic.drupal.org/node/2940575>
- **WordPress**: <https://wordpress.org/documentation/article/revisions/>; Polylang, <https://polylang.pro/documentation/support/guides/synchronized-posts/>, <https://polylang.pro/documentation/support/guides/translating-urls-slugs/>; WPML, <https://wpml.org/documentation/translating-your-contents/posts-and-custom-post-types/>
- **Wagtail**: <https://docs.wagtail.org/en/stable/advanced_topics/i18n.html>, <https://github.com/wagtail/wagtail-localize/blob/main/README.md>
- **Contentful**: <https://www.contentful.com/developers/docs/tutorials/general/setting-locales/>, <https://www.contentful.com/help/content-and-entries/versions/>, <https://www.contentful.com/help/localization/locale-based-publishing/>
- **Strapi**: <https://docs.strapi.io/cms/features/internationalization>, <https://docs.strapi.io/cms/features/content-history>, <https://docs.strapi.io/cms/api/document-service/locale>
- **Payload**: <https://payloadcms.com/docs/configuration/localization>, <https://payloadcms.com/docs/versions/overview>

**What we take.** The systems that keep languages apart (WordPress, Wagtail)
get history, drafts and publishing per language for nothing; their price is
that shared facts are copied and drift. The systems that keep languages
together (Contentful, Payload) store a shared fact once; their price is that
a version, a draft or a conflict is about all languages at once. This design
keeps the words apart and the facts together: a translation is an item, and it
holds nothing but words.

## The translation item

### Shape

| | Value |
|---|---|
| Kind | `translation`, code 8, a row of `item_kind`, not searchable until T9. Codes 6 (`tile`) and 7 (`menu_link`) are taken by open work |
| Type | one type, `translation`, seeded by the migration. A site never sees or edits it |
| Link to the original | `item.host_id`, as a comment has: a foreign key, deleted with the original |
| Language | `item.language`, a foreign key to `language` |
| Words | `title` and `fields`, holding only fields that can be translated |
| Status | 1 published, 0 not. A reader sees a translation when it and its original are visible |
| Stage | always its original's |
| Site | always its original's (`tenant_id`) |
| Versions | `item_revision`, like any item |

Its fields are checked by **the original's type**, not by its own: the
constraints of the original's fields apply to the words, except `required` (a
language with only a title is a valid start) and `unique` (a claim is about
the original).

**How it differs from a comment.** Both hang on a host. A comment stands in a
thread, there are many, each has its own page and its own fields. A
translation has no page: `/item/{its id}` answers 301 to its original's
address in its language, or 404 to a viewer who may not see it. There is one
per language, its fields are its host's, and it is read in the same statement
as its host.

```sql
INSERT INTO item_kind (name, code, searchable) VALUES ('translation', 8, false);

ALTER TABLE item ADD CONSTRAINT item_host_by_kind
    CHECK ((kind IN (1, 8)) = (host_id IS NOT NULL));

CREATE UNIQUE INDEX idx_item_translation_language
    ON item (host_id, language) WHERE kind = 8;

-- What the words were made from. NULL: not recorded. No foreign key: a
-- revision is immutable, so deleting the source could not clear it.
ALTER TABLE item_revision ADD COLUMN source_revision_id UUID;
```

The check also holds that a comment has a host, which no constraint said
before. The migration stops, and names the row, when a statement written by hand
left a comment without one or gave a host to an item of another kind.

A trigger keeps what a constraint cannot say: the host is not a comment, a
submission or another translation; the language is not the host's own; stage
and site are the host's. The stage and site are checked at commit (a deferred
constraint trigger), because a publish moves an item and its translations in
one statement, in no fixed order. A stage move of one item (`move_dependents`)
and a publish, which an undo is too, move its translations with their references in
one function, `stage::hosted::move_with`, one statement for all of them. The
date a translation changed is left alone, as a move changes no word. The locks
have one order: an original before its translations. Whoever holds the
original may lock them, a save of a translation locks its own row and never the
original after it, and a translation that is being added waits for the
original (the trigger takes it `FOR SHARE`), so none is left on the wrong
stage. Whoever locks items by a list or a condition orders them `kind = 8, id`,
and a rebuild writes the translations of a page in a transaction of their own:
by id alone it could take a translation and then wait for whoever deletes its
original, who waits for the translation. A new reference takes its target
`FOR KEY SHARE`, so a save that makes a translation refer to its own original
locks the original first. A migration that writes translations and then
alters `item` in the same transaction runs `SET CONSTRAINTS ALL IMMEDIATE` between the
two, because PostgreSQL alters no table that has checks waiting. Changing an item's
language to one it already has a translation in is refused with a message that says so.

`source_revision_id` is the original's version that was on the translator's
screen: the form carries it, and a writer that names none gets the current one.
A removal keeps that of the words it removes. It lets a screen say "the original changed since". It is written from
T3 on, because a version cannot be changed afterwards to add it.

### One per language, in every stage

The unique index gives one translation item for an item and a language in the
whole site, whatever the stage. The primary key of `stage_item_revision`
(stage, item) gives at most one pending version of it in each stage. Together:
one translation for each item and language in each stage, held by the database.

A language that is **started in a stage** needs a row before it has anything
on Live. The save creates the item with status 0, an empty title, empty
fields and no current revision, and puts the words in the stage's pending
revision, whose base is NULL. Nobody on Live sees it. A second stage, or
Live itself, that starts the same language finds that row and adds its own
version to it, so two people who start Italian at once meet as an ordinary
conflict with both texts kept, not as a failed insert. Discarding the stage's
version removes the row when no version is left.

### Which fields it holds

A field is **translatable** or **shared**. By its type:

| Field type | By default |
|---|---|
| `Text`, `TextLong` | translatable |
| `Link` | its title is translatable, its address is shared |
| `PageBuilder`, `Blocks`, `Compound` | the words are translatable, the layout is shared (T8). Until T8, and where a translation holds a whole value of its own, that value is used whole |
| numbers, dates, booleans, e-mail, files, media, references, categories, lists | shared |

Until T8 a field of `PageBuilder`, `Blocks` or `Compound` is translated whole.

A tile keeps its settings in fields too, and some of those are texts: which menu,
which gather, which spread, which languages. They are no words, so in a type of kind
`tile` the fields its renderer reads as settings are shared, whatever their type
(`content::tile_kind::share_settings`, since T11). That is read from the type each
time and never stored, so a type says only what its owner chose. Its body, and the
label and placeholder of a search box, are translatable. A system field (`settings.system`),
which the kernel writes and no form shows, is shared too: the MIME type of a picture
is stored as a text, and is a fact.

`settings.translatable` on a field turns it over, so that a site can have a
photo with words in it for each language. A plugin's field kind that says
nothing is shared. Stored as `null` it says that the field is what its type is
anyway: on a tile's setting that is a choice, each language its own, and not the
same as no key. The form of a system field does not offer the choice, since the
kernel writes the value and there is nothing to choose.

For a link, `true` gives each language an address of its own and `false` shares
the title too. A plugin's declaration of a field never changes what a site chose.

A shared field is never written to a translation: the screens do not offer it,
and a value sent for it is left out of the save, with a line in the log. A
price that changes on the original has changed in every language. A key that is no
field of the type is stored as it is sent, as it is for an item.

A link in a translation is its title alone, under `_words`, while the rest of it
is the original's: the address, the item it leads to and whether it opens in a
new tab. A translation that was sent the link without a title keeps an empty one,
and the page shows none.

A link that each language had its own address for, and that has one address now,
stays in the translation whole, unseen but for its title. That is the language's
title until a save writes one under `_words`; an entry there without a title says
that the language has none of its own any more, and the original's shows. Turned
back, the link has the language's address again, with the newest title.

On the translate screen an empty title box means "not translated", unless the box
was empty when the form was opened: a link that says it has no title, and one
nobody translated, are both saved as they were.

**A save carries forward what it does not show.** Words of a field that was
removed from the type, was made shared, or belongs to a block that is gone, are
copied into each new version, unseen. So they come back when the field does,
and content retention, which deletes old versions, never deletes the only copy.

**Turning `settings.translatable` off**, in the field form or by a config
import, is refused while a translation holds a value that differs from its
original's, as an import that removes a field holding values is. For a link that
keeps its title in each language, the value that counts is its address. The refusal
lists them, and the person can then confirm on the form. An import cannot
confirm: it names the field, and goes through once the form was confirmed.
Confirming moves no value: they stay in the translations, unseen, and are
shown again when the field is turned back.

### Reading: one merge function

`content::translation::overlay` puts a translation's words over its original.
It is the only code that does, for the item page, the JSON API, menus, tiles
and listings. A word the translation does not have shows the original's. A
field that is now shared shows the original's.

A listing merges in SQL, as today: `item.fields || _tr.fields`, which replaces
whole fields. That is right for a field that is translated whole. Where only a
part is (the title of a link, the words of a block), a merge of whole fields
would lose the shared part. So those words are kept under one key of their
own, `_words`:

```json
{ "body": { "value": "...", "format": "filtered_html" },
  "_words": { "booking": { "title": "Prenota" },
              "layout": { "FeatureBanner-1": { "heading": "Il casale" } } } }
```

The listing returns the key, and the function puts the words in place after
the rows are read. Field access is applied after the merge, as today.

### Listings, search, counts and the sitemap

- **Listings and gathers** say `kind = 0`, so they never show a translation
  row. Another language is a join on the original's row, so a page of 20 is 20
  items in every language. A gather can ask for `kinds: ["translation"]`: that
  is a translator's work list.
- **Counts** (`item_aggregate`, the dashboard, an author's items) leave
  translations out through the standalone predicate.
- **The sitemap** lists the original, once for each published language.
- **Admin content** shows the original, with its languages, as today.
- **Search** finds the original's words until T9. Then a match in a
  translation gives the original, at its address in that language, once.
- **Comments, votes and follows** point at the original. A translation is
  refused as a target.

### What `item_translation` becomes

**A read only view.** It keeps its name and its columns, and shows the
published translations on Live:

```sql
CREATE VIEW item_translation AS
SELECT i.host_id AS item_id, i.language, i.title::text AS title, i.fields,
       i.created, i.changed, i.tenant_id,
       COALESCE(r.ai_generated, false) AS machine_draft
FROM item i LEFT JOIN item_revision r ON r.id = i.current_revision_id
WHERE i.kind = 8 AND i.status = 1
  AND i.stage_id = '0193a5a0-0000-7000-8000-000000000001';
```

`INSTEAD OF` triggers refuse every write with a message that names the host
functions, as the `comment` view does. The kernel itself reads `item`. There
is no second place to write, and [no lookup table](#speed-measured) is needed:
the measurements say the direct read is fast enough.

The `fields` column shows a link's title under `_words`; `list-translations`
gives the whole link, put together by the merge function.

A gather names one word of a translation as `fields._words.booking.title`, and the
rule of the field `booking` decides it, in a column, a filter and a sort. One that
names `fields._words`, the words of every field at once, is refused.

`machine_draft` becomes `item_revision.ai_generated`, a column that exists and
that nothing writes yet. So the mark belongs to a version: a person's
correction clears it, and going back brings it back.

## The two shapes we rejected

**All languages inside the item's own revision.** Every save makes a version
of the whole item. An Italian fix and an English draft are then two versions
of one thing: on a moderated item the fix either waits for the draft or
publishes it, and a stage that holds the English change reports a conflict
with the Italian one. Going back in one language means merging one language's
old words into the newest version of all the others, and asking about the
shared values. Each version also copies every language.

**A separate revision table for translations.** The history would be easy. The
drafts, moderation states, stage pointers, review entries, undo, address
claims, retention and erasure would each have to be built again for it. That
is a second copy of what items do.

## Worked examples

"Il casale" is an item with an English original and Italian, French and German
translations. E1, I1, F1 and G1 are the current versions.

### An Italian fix while something else is unfinished

**An unpublished English draft.** The type is moderated. Anna saves an English
draft E2: a version of the original, not current. Bruno fixes the Italian: I2,
a version of the Italian item, current. Readers of Italian see I2, readers of
English still see E1, and Anna's E2 is untouched. When E2 is published, the
Italian screen says the original changed since I2 was written, because I2
records E1 as its source.

**A stage that holds an English change.** Stage "Spring" holds E2 with base E1.
Bruno saves I2 on Live. The publish of Spring compares the original's current
version, still E1, with its base: no conflict. The Italian item has no entry
on Spring. Live ends with E2 and I2.

**A stage that holds an Italian change.** Spring holds I2a with base I1. Bruno
saves I2b on Live. This is a real conflict, two texts of one language, and
review shows it as every item conflict is shown, with both texts. Both are
versions of the Italian item, so neither is lost whichever is chosen.

### Going back in one language

The Italian has versions I1 to I4. Bruno opens the Italian history and goes
back to I2. That makes I5, with I2's words, and I3 and I4 stay in the history.
English, French and German have no new version. The price, changed last week,
stays as it is: it is on the original. If I2 has words for a field that has
since been removed, or that is the same in every language now, the screen says so
and the words stay in I2.

I5 is a save of I2's words (`ItemService::revert_translation`), so it is decided
and checked as any save is. It says that it was made from the version of the
original that I2 was made from, not from today's: the words are that old. It is on
the site if I2 was, so going back to the version of a removal takes the language
off the site again. Going back to the words that are there makes no version.

A title of a link that the original has not got now is in no whole link. I2's
comes back all the same, under `_words`, where it waits for the link; and when I2
had none, a later title goes. A field that the translator may not change and that
I2 has other words for refuses the whole step. Where I2 has none, the field stays as
it is, and when that is all that differs the screen says that the translation stays
as it is, not that it has these words already.

The history has one address, under the original:
`/admin/content/{id}/translate/{lang}/revisions`. The screens are the item's own
(`routes::item::history_page` and its neighbours). The version screens of an item
answer 404 to a translation's id.

Going back on the **original** does change shared facts, for all languages,
because there is one price. The list of its versions names, at each version, the
languages that going back to it would change besides, and in which fields: a
shared fact, a text or a title a language has not got of its own, and whether the
item is on the site. The description of the tool `item_revert`, which a person reads
before they apply what an agent proposed, names them too. Nothing is said of a version
that going back to changes nothing on the site: on a moderated type that save can
be a draft, as every save that continues a draft is.

Retention takes no draft that waits: of an item and of a language, the latest
version on Live stays however old it is. It counted from its own date, so a draft
nobody touched for the kept time was deleted (mended in T5, for items too). The undo of
a published deletion follows the same rule: it brings back what the sweep would have
left, so a draft that waited longer than its kept time waits again.

### When the original changes

Each version of a translation says which version of the original it was made from.
When the original's current version is another one, the translation's screens
compare the two, and say so if something a translator translates differs: the
title, a field that is translated whole, the title of a link. A new price is
nobody's work, so it is not mentioned. A translation that does not say what it was
made from, as those from before T3 do not, has no note until it is saved again.

The version it was made from can be gone: the site keeps versions for a time, and
`trovato item revision-delete` deletes one. Then nobody knows whether the words of
the original changed. The note says that, in words of its own, and the list of
languages does not call it a change. A save clears it like the other.

A translator who finds that the words still fit **saves them as they are**. A save
without changes makes no version, but for this one: the form names the version of
the original it showed, and when that is the current one and its words are not those
the translation was made from, or that is not known, the save makes a version with
the same words that says it was made from the new one. It is as old as the words were, and its log reads "Checked against the original". A
plugin or an import that writes the words that are there does not say what it
looked at, and still makes no version.

A translator is told only of fields they may view, so their save says nothing of the
others. When one of those changed too, a version they save keeps what the one before
it was made from, and whoever may view the field still has the note. Theirs stays as
well when something changed that they do see, and says who can settle it. A save of
theirs without changes makes no version then. Who may read the history but not open
the form has the note without the advice to save.

`trovato domain rewrite-links` gives the original a version with other text and
nothing to translate. A translation that was up to date gets a version, in the same
transaction, that says it is of the new one, whether or not it held the address
itself; one that was behind stays behind. Where only a draft that waits holds the
address, only the draft gets a new version, for an item and for a language: what
readers have is not touched. The count and the examples of a dry run have it.

We rejected a button of its own: it would
be a second way to say what the save says, with a route, a tool and a permission.

### On a stage: one language, or all of them

Spring holds changes to the English, the Italian and the French.

- **Review** lists three entries, grouped under "Il casale", each with its
  language, its before and after, its author and its own approval.
- **Publish all**: one transaction makes E2, I2 and F2 current.
- **Publish the Italian alone**: the publisher puts the English and the French
  on `hold`. Today a publish can leave behind only entries that conflict, so
  the resolution gains a list of entries to hold, for every kind of entry. The
  held ones stay on the stage.
- **An original that is new on the stage**: its translations cannot go before
  it. Holding the original holds them. Holding one language of it moves the
  words of that language into a pending revision and leaves the item, on Live,
  as a language that has been started and not published.
- **Discard the French**: its pending revision goes; the others stay.
- **Undo**: the undo stage has one entry for each language that was published,
  and the same choices. Undoing the first publish of a language makes a
  version with the same words and status 0: the language leaves the site and
  its words stay. If the original was new in that publish, undo deletes the
  original, and its translations go with it as it goes: all of them, with
  their versions, are in the undo record of that undo.
- **The stage deletes the original**: its translations are listed as going
  with it. The deletion records the current version of each translation when it
  is staged. A translation that was added or changed on Live since, or that has
  a pending version on another stage, is a conflict of the deletion, as a
  changed address is today. This holds for an undo that deletes, too. A
  translation held back holds the deletion. The undo record keeps each
  translation with its versions, and undo puts them back.

  What the deletion records is `stage_deletion.base_version`: the id and
  current version of each translation, as text, and the empty text for an item
  with none. A deletion that knows its item's version and not its translations
  (from an undo record made before translations were items) takes any
  translation for a change; one that knows neither goes by time, as for the
  item. A translation that is gone since is no conflict: there is nothing left
  to lose. The rule is in the Lean model of the plan
  (`translated_since`, theorem case `byTranslation`).

### An address for each language

`/it/il-casale` belongs to a version of the Italian item, as `/the-farmhouse`
belongs to a version of the English one (`item_revision.alias`, BG15x). I2
changes it to `/it/casale-antico`: the Live `url_alias` row of that language
now names I2, and the old address redirects. Going back to I1 brings the old
address back; if another item has taken it since, the save keeps the current
address and says so. A version saved before T7 records NULL, "not recorded",
and going back to it leaves the address as it is. On a stage the new address answers on the stage only.
The row's `source` stays `/item/{original}` with the language, so the language
switcher and every link work as they do now.

### Deleting things

- **An item**: its translations and their versions go with it, by the foreign
  key. Today they stay behind.
- **A translation, "Remove"**: a new version with status 0. Readers get the
  original's words, and an editor can go back. `delete-translation` does the
  same. The translate screen shows the words of a removed translation, and saving
  them brings it back, as going back in its history does. A config export has them
  too, with `status: 0`.
- **A translation, "Delete for good"**: deletes the item and its versions,
  after a page that says how many versions go and which stages hold one. It
  needs the permission that deletes the original. It holds the original first, as
  every write of a translation does. The newest version and the number of them are
  sent with the request, and when either is another by then nothing is deleted and
  the page asks again: the newest alone would miss a version with an older date. The
  tool `item_translation_delete` needs both too. A call without them is refused, and
  the refusal says what they are, so a proposal names what it takes, and one applied
  days later, or sent twice, takes nothing it did not name.
- **One version**: as for any item, `trovato item revision-delete`. A current
  or pending version is refused. The screens of a language do not offer it, so
  that only Delete for good deletes words there.
- **An account**: a person's own items go, with every translation of them. A
  translation they wrote of someone else's item is that item's text: it stays,
  and its author and the author of its versions become the anonymous account, as
  the author of any version kept after an erasure does. Without
  this rule the erasure, which deletes the items a person wrote, would delete
  a site's Italian with its translator. Translations are in the person's data
  export.
- **Content retention**: a translation goes when its original goes, never by
  its own age. Its old versions expire after the same number of days as its
  original's, never the current one nor one a stage holds. A past version that
  `trovato import` brings has no such number, as an item's has none.
- **A language**: deleting a language that has translations is refused, with
  their number. Removed ones count: their words would go.

### Imported items

`trovato import` writes a version for each item it writes. Config import did
so for moderated types only. This design needs every write of words to make a
version, for two reasons: going back is only as good as the versions kept, and
a stage detects a change on Live by the version's id. Since T1 config import
writes one for every item it creates or changes. Words that an earlier import
put on a page without a version would still have been lost to the next save, so
T1 also gave a version, once, to every item whose words were not its current
version's.

Since T10 a file of `trovato import` brings languages: a `translation` record is the
words as they are now, and `revision` records with the translation's id are their
history. Both go through the one door, which takes the ids, dates and authors the file
gives (`translation::Recorded`). Where a form leaves a value out that a translation
cannot hold, a record with another value than the original's is refused, since nobody
reads a log after an import of 50,000 lines. A past version never sorts after the
current one, or it would be read as a draft that waits. What the words were made from
is what the file says; when it says nothing, the original's current version for the
words as they are now, and not known for a past version. What a translation stores
of a record depends on the original and the settings of the time, so whether a record
is stored already is not asked of `compose` alone but of `translation::recorded`. A
past version's own value of a shared field is left out, with a warning of the import.
The door refuses a past version of a language that is not there: it would become the
published words. The rules of the record are in
[`import.md`](import.md#translation).

## Who may do what

The rule is about the original. `decide_item_access` gets a step for kind 8
beside the comment's, `step_translation`, with the same step in the Lean
model.

| Action | Rule |
|---|---|
| See a published translation | who may see the original |
| See a draft or an old version of one | who may translate the original; `view revisions` alone is not enough, since an old version may never have been public |
| Go back in one language | who may translate the original |
| Translate **content** | who may edit it; or who has `translate content` and may see it, as today |
| Translate **media, tiles, menu links, tags, profiles** | who may edit that item, by its own kind's rule, as today |
| Publish a translation of a moderated type | the transitions of the original type's workflow |
| Read or write one field | `tap_field_access`, asked with the original's type and the original; the translate form has no box for a field its translator may not view, and its save keeps the words of it |
| Delete for good | who may delete the original |

The screen asks this rule of the original at every address
(`routes::translation_home::may_open`), and the tools ask the same. One difference
stays on content, as before T3: its form asks for `translate content` by name, so
who may edit content and lacks it reads the history, goes back and uses the tools,
and does not open the form. On the other kinds `translate content` opens nothing.

The author of a translation has no rights from being its author. "Edit own" is
about the original's author.

**Moderation.** A translation of a moderated type follows the workflow of that
type, with a state on each of its versions: a translator who may not publish makes
a draft. `content::moderation` decides, with the original's type and the state of
the language's own latest words (`content::translation_drafts::decide`), under the
lock the write holds. Translations from before T5 have no state and are read as
published ones.

- **A draft beside published words** is a version that is not current, on Live, as
  an item's is. The row keeps the published words, and every reader reads the row.
  A first translation that is a draft is a row that is not published.
- **A save goes on from the latest words**, a waiting draft before the published
  ones. A form says which version it shows, or that there was none. When the latest
  words are not published and are not the ones it showed, the save is refused once and
  the form comes back with what was typed: over a draft beside published words, over a
  first draft, and after somebody took the language off the site. The refusal names the
  version it was refused for, and the form that comes back has that one; a form shown
  again for a mistake keeps the one it was opened with. A plugin or a tool that does not
  say what it was shown is not asked. An item has no such check, and going back has none
  either, on an item or a language.
- **A draft or taken off** is told apart by the state: a state whose words take the row
  (`default_revision`), as Archived does, is not a draft. On a type that is no longer
  moderated the states of the built in workflow say it, and any other state is a draft,
  so that nothing is published by mistake.
- **Its files are kept.** A file that a draft names gets its media item when the draft is
  saved, as with every save, so the cleanup of unused uploads leaves it. The references
  are the row's, so nobody is served the file for reading the item before the words are
  published.
- **Remove** is the move from published to archived, asked of the published words. A
  draft that waits is written again on top, so it goes on waiting. Who has no such
  move cannot take a language off the site.
- **Going back** asks for the status of the old version, as on an item: a published
  version is published again, and a draft over published words archives them. While
  a draft waits, going back to a published version goes on with the draft: the old
  words wait in its place until somebody publishes them.
- **An import** that would change words a draft waits beside is refused on a moderated
  type, as for an item.
- **A clone** is new content: its languages get the published words, in the default
  state.

For a type without moderation nothing changes for whoever saves as before: saving
publishes. The form has a box, **Published**, and without it the words are a draft,
beside the published ones or alone. Whoever may translate may use it. Such a draft
records the state `draft`: a version that is not published and has no state was
made by a removal, and the two are shown, and gone back to, differently. There an
import publishes its words and the draft goes on waiting beside them.

The list of moderated content is the one place where a translation has a row of its
own. A row is for who may translate the original, and leads to the version that
waits.

Comments and form submissions are not translated: they are what one person
said, in the language they said it in.

## Speed, measured

A scratch database: PostgreSQL 17.11 in a container with 2 GB of shared
buffers, on a workstation. It holds 1,000,000 published pages and 4 translations of each,
with about 2,900 characters of text for each language. None of its SQL is in the
repository. Three ways:

- **A**: today's `item_translation` table.
- **B**: translation items, read directly through
  `idx_item_translation_language`.
- **C**: translation items, with a derived lookup table of the shape A has.

The item page is three statements: the item, its Italian words, its list of
languages. The gather page is the kernel's statement for 20 items in Italian,
newest first from a random date, returned as JSON. Four connections, a random
item each time, statements prepared as the kernel sends them, the two ways in
turn. The figures are the medians of single runs, lowest to highest.

| Page | A and C: a separate table | B: read directly |
|---|---|---|
| Item page, everything in memory (5 runs each) | 0.06 ms | 0.06 to 0.07 ms |
| Gather page, everything in memory (5 runs each) | 0.69 to 0.75 ms | 0.69 to 0.74 ms |
| Database pages for one item page | 6.1 | 6.2 |
| Database pages for one gather page, in memory | 336 | 337 |
| Database pages for one gather page over all the data | 336, of which 40 not in the database's memory | 338, of which 43 |

C has the shape of A and reads it by the same plan, so A and C were timed as
one: a table of today's shape in the database that also holds the translation
items. A in a database of its own gave the same times as C, 0.17 ms against
0.17 to 0.18 ms for the item page, with statements that were not prepared.

**One set of runs said otherwise, and why.** Over all the data, on a machine
that other work kept busy, B took 1.5 to 26 ms for a gather page where A took
1.0 to 4.2 ms, in every round. Both read the same number of pages by the same
plan. One read took 0.01 ms for A and 0.04 to 0.1 ms for B: the old table was
in the operating system's file cache after many runs, and the new rows had
just been written and were not. With both in memory the difference is gone.
It does say something about the upgrade: **the first readers after it find a
cold table**, as after any move of rows.

**What "too slow" means.** The lookup would be worth its second copy if the
direct read added more than 1 ms to the median of an item page or of a page of
20, or read more index pages per item than the table does, or had a plan that
grows with the number of translations. None is so: both read one index entry
and one row for each item, and the same number of pages to within one in a
hundred.

**Decision: translation items are read directly. There is no lookup table.**
If a later measurement on a real site passes that limit, a derived table can be
added behind the merge function without touching what stores the words.

### The plans

Item page, the Italian words, A:

```
Index Scan using item_translation_pkey on item_translation (actual time=0.051..0.051 rows=1 loops=1)
  Index Cond: ((item_id = '01940007-a120-7000-81c7-520c6fb82909'::uuid) AND ((language)::text = 'it'::text))
  Buffers: shared hit=2 read=2
Execution Time: 0.057 ms
```

The same, B:

```
Index Scan using idx_item_translation_language on item (actual time=0.118..0.118 rows=1 loops=1)
  Index Cond: ((host_id = '01940007-a120-7000-81c7-520c6fb82909'::uuid) AND ((language)::text = 'it'::text))
  Filter: (status = 1)
  Buffers: shared read=4
Execution Time: 0.122 ms
```

The list of languages: A is an `Index Only Scan` (4 buffers, 0.011 ms), B an
`Index Scan` that also reads the status (4 buffers, 0.004 ms).

Gather page, A:

```
Limit (actual time=0.278..0.718 rows=20 loops=1)
  Buffers: shared hit=268 read=38
  ->  Nested Loop Left Join (actual time=0.277..0.716 rows=20 loops=1)
        ->  Index Scan Backward using idx_item_created on item (actual time=0.034..0.062 rows=20 loops=1)
              Index Cond: (created < 1730000000)
              Filter: (tenant_id, status, stage_id, kind = 0 and type)
              Buffers: shared hit=6 read=5
        ->  Index Scan using item_translation_pkey on item_translation _tr (actual time=0.005..0.005 rows=1 loops=20)
              Index Cond: ((item_id = item.id) AND ((language)::text = 'it'::text))
              Buffers: shared hit=76 read=4
        SubPlan 1
          ->  Index Scan using item_aggregate_pkey on item_aggregate _n (rows=0 loops=20)
Execution Time: 1.223 ms
```

Gather page, B:

```
Limit (actual time=0.775..2.116 rows=20 loops=1)
  Buffers: shared hit=237 read=45
  ->  Nested Loop Left Join (actual time=0.743..2.080 rows=20 loops=1)
        ->  Index Scan using idx_item_content_created on item (actual time=0.100..0.194 rows=20 loops=1)
              Index Cond: (created < 1730000000)
              Filter: (tenant_id, status, stage_id and type)
              Buffers: shared hit=3 read=8
        ->  Index Scan using idx_item_translation_language on item _tr (actual time=0.013..0.014 rows=1 loops=20)
              Index Cond: ((host_id = item.id) AND ((language)::text = 'it'::text))
              Filter: (status = 1)
              Buffers: shared hit=70 read=10
        SubPlan 1
          ->  Index Scan using item_aggregate_pkey on item_aggregate _n (rows=0 loops=20)
Execution Time: 3.742 ms
```

These are single runs, the second the first query after an index build: read
them for their shape and use the table above to compare. The filter lines are
shortened. C has the plan of A.

**A listing index must leave translations out.** With `idx_item_created` as it
is, a listing walks four translations for each item it returns. With an index
`(created DESC, id DESC) WHERE kind = 0` it does not. The first part of T3 brought
that index, and `idx_item_listed_created` (`kind <> 8`) in place of
`idx_item_created` for the listings that show other kinds too. Both are needed:
beside 800,000 comments, the newest 20 of 200,000 pages are 8 database pages
through the first and 54 through the second.

Every account has a profile since BG11 part 14, and a profile is listed by none
of them either: `idx_item_no_profile_created`, `_changed`, `_title` and `_sitemap`
(`kind NOT IN (4, 8)`) serve what shows no profile. The first three stand beside
the `idx_item_listed_*` ones, which a gather that lists profiles still reads.

**A listing must say the condition itself.** PostgreSQL uses a partial index only
when the statement implies its condition. A gather that names its kinds asked
for them with a subquery on `item_kind`, which implies nothing, so it now says
`item.kind NOT IN (4, 8)` beside it (`item.kind <> 8` when it names profiles).

## Cost at scale

100,000,000 items in 5 languages is 400,000,000 translations. From the bytes
measured above, for text that hardly compresses (real prose takes less):

| | Table bytes each | Index bytes each | 400,000,000 of them |
|---|---|---|---|
| Today: a row of `item_translation` | 3,445 | 81 | 1.41 TB |
| A translation item, `item`'s indexes as they are | 3,486 | 552 | 1.62 TB |
| **A translation item, listing indexes without translations (T3)** | 3,486 | 213 | **1.48 TB** |
| Each version kept (`item_revision`) | 3,433 | 215 | 1.46 TB for one version of each |

The 213 bytes were measured on the migrated schema: 200,000 pages with 4
translations each, every index rebuilt, with the translations and without. An
earlier figure here, 118, was too low. What a translation still enters serves
more than listings: `idx_item_site_page` (50 bytes), which walks every item of a
site; the unique index on original and language (41); the primary key (32);
`idx_item_group` (32); `idx_item_comment_thread` (17), through which deleting an
original finds what goes with it; and six narrow ones, 7 bytes each.

So the item itself costs 5 percent more than today's row. The history costs one
more copy of the words for each version, as it does for every item: with one
version each, translations take about 2.9 TB where they take 1.4 TB today.
Content retention (`retention_days`) is what limits it.

Each row more is a row in the one table every item is in, so the indexes of
`item` matter. As they are, a translation enters all of the ones that are not
partial. The first part of T3 rebuilt those that only serve listings with
`WHERE kind <> 8`: they are named `idx_item_listed_*`.
PostgreSQL proves that condition from `kind = 0`, from `kind = 1` and from
`kind NOT IN (1, 7, 8)`, so every listing still uses them; it does not from
`kind <> 1`, which is one more reason for the standalone predicate.

| Page | Statements today | After |
|---|---|---|
| Item page, translated | item, words, languages | the same three |
| Gather page, translated | one, with a join | one, with a join |
| The same, in a stage | one, with the stage's versions joined for the original | one, joined for the translation too |
| Saving a translation | one upsert | what saving an item costs: a version, the row, its references |

Saving is the one thing that costs more, and it is what buys the history.

## Plugin API compatibility

| A plugin uses | After |
|---|---|
| `list-translations` | the same: published, on Live, at most 100 ids |
| `get-item`, `save-item`, `delete-item` with a translation's own id | as for an id that is not there |
| `save-translation` | the same call and answers. It makes a version. A shared field in it is left out; a whole link is accepted and its title kept. On a moderated type it goes on in the state the words are in, or makes a draft beside published words the user may not publish; a first one starts as new content does; a move the user may not make is `-60` |
| `delete-translation` | the same call and answers. The words stay in the history. On a moderated type it is the move to archived, or `-60` |
| A join or query on `item_translation` | the same names and columns, from the view. An open draft never shows. In `fields`, a translated link is its title under `_words` |
| `db` writes to `item_translation` | refused. The plugin guide already said not to |
| The table in `db_tables` | any plugin may name it, to read. The kernel's other tables stay closed to `db` |
| `tap_item_update` | fires with the original when its words on Live change, as today. Of a tag `tap_categories_term_update` fires instead, with the tag as stored: no item tap hears of a tag |
| Other item taps | never fire for a translation |

On a moderated type `save-translation` follows the workflow since T5: it does
what `save-item` that names no state does there. That is a change of when readers see the words,
so it is made before 1.0.0. Everything a plugin may want later (versions of a
translation, drafts, an expected version on a save) can be added; nothing here
stands in its way.

The frozen contract changes by addition only: no host function, tap or error
code is removed or changes its form.

## Upgrades

T3 moves the words. It is an `_incompatible_` migration with planned downtime,
in three files, like the move of the comments: checks and constraints first,
with nothing changed when they fail; then the rows, 10,000 at a time, by a
procedure that goes on where it stopped; then a count, and the view.

**Checks that stop it**, each with the rows and a query in `UPGRADING.md`: a
title longer than 255 characters; a language the site does not have; a
translation into the item's own language; a translation of a comment or a
submission, which only a config import could have made; a type of the site's
own named `translation`. The checks read the rows of `item_translation`, those
of `stage_retired_copy_translation` whose item exists, and the translations
inside undo records, so that T6 and a later undo cannot meet a row that does
not fit. An undo record that does not fit can be pruned instead of repaired
(`trovato stage prune-publishes`).

**Each row** becomes an item with the row's `created` and `changed`, and one
version. The version is dated by the move, and its log line gives the row's own
date. Its author is the `system` account, because the table never recorded one.
Every key is kept, with two exceptions that lose no words:

- a shared field whose value equals the original's is a copy, and is left out, and
  so is a link that is no object (a list of links) and equals it;
- a link whose address equals the original's keeps its title, under `_words`.

Copies are compared strictly: a field that is `null` in one and absent in the
other differs, because a template can tell. A row whose `fields` is no object,
which nothing ever showed, keeps the value under `_fields`; `null` becomes none.

A shared field whose value **differs** is shown on the page today. The
migration keeps it, sets `settings.translatable` on that field, and lists the
field in its output. `UPGRADING.md` says to export those types to the site's
config files, and an import that would turn the setting off again stops, as
above. An owner who finds a stale copy there turns the setting off by hand.

The first file also stops at anything of the site's own that depends on the table
(a view, a foreign key), because the third could not drop the table under it, and
nothing of the site's is removed for it.

So no page loses anything on the day of the upgrade, and no words are lost. (A
picture that only a translation uses starts to show to visitors, who were refused
its file.) This is also
why the rule about shared fields arrives **with** the move and not before it: a
release that left shared values out while saves still overwrite would lose the
ones that differ.

**Rows whose item is gone** are words of items somebody deleted. They are
deleted; the query to save them first is in `UPGRADING.md`.

**`stage_retired_copy_translation`** holds the translations of the stage copies
that were retired. T3 leaves it alone. T6, which gives a stage its own version
of a translation, moves them: a row whose stage and item exist becomes the
stage's pending version, if the stage has none for that language. Its base is
NULL, so a text on Live in that language is reported as a conflict and never
overwritten in silence. Any other row whose item exists becomes an old version
in that language's history. A row whose item is gone is deleted, as above. The
empty table is dropped in the next release. The function
`stage_retire_item_copies()`, kept for a stage that is converted late, deletes
from `item_translation`; T3 redefines it to keep the translation items of a copy
there, each with its status and all its versions, in two columns it adds.

**The plugin's table becomes the kernel's.** Uninstalling the plugin then
removes the screens and no longer destroys every translation. Giving the table
up in the manifest is not enough: an uninstall drops every table that the
plugin's applied migrations create and no kernel migration does
(`plugin/lifecycle.rs`), and dropping a view as a table fails. So T3 makes the
uninstall leave alone the names of the kernel's views too. The plugin's
migrations 001 to 004 stay in the manifest and do nothing when the view is
there.

**Undo records** made before T3 hold translations as rows, under
`translations`. Undo turns them into items by the function the migration uses,
`translation_into_item`, which stays for that. A record made since does not hold
the rows of the view as well.
A record that keeps translations as items has them under `translation_items`,
each with its row, its versions and its publish history; an undo that cannot
put every one of them back (its language was removed since, or its row is there
again) puts nothing back and says why.

**Config files** keep their name and format. A `status` key is added, 1 when
it is missing. A link is exported whole, so a file reads the same as before. One
that is held whole beside a newer title is exported as those two, each as stored.
Tags that are items are not exported yet, and no screen makes one, but a translation of
one would be: a file about an item that the import does not have. The part that exports
tags as items writes both, and until then leaves the translations of tags out.

## Planned work checked for waste

| Planned work | Verdict | Why, and what to do |
|---|---|---|
| Page builder translation, words by block id inside `item_translation.fields` | **must wait for T3**, and changes a little | The words by block id are right and stay. They go in the translation item, under `_words`. Built on the table, its save, its screen's version handling and its import would be written twice. It is T8 |
| An item's address on its version (`item_revision.alias`, BG15x) | **fits as planned** | A translation is an item, so its version has the same column. BG15x's "a translation's address is refused in a stage" is lifted by T7. One condition, for whichever of BG15x and T3 lands second: until T7 a translation's version records NULL (not recorded), never the empty string, which means "no address" and which going back would obey |
| An address for each translation, with the language switcher | **must wait for BG15x and T3**; its stage half for T6 | It is T7. A save that writes `url_alias` for a language without a version would be rewritten |
| Media, tiles, menu links, tags and profiles becoming items | **fits as planned** | None may add a table or columns for its own translations. Moves already open that read `item_translation` keep doing so; T3 changes the readers in one place |
| Translations of those kinds | **must wait for T3** and their own move | The mechanism is the same; each needs only a Translate tab. It is T11 |
| Stages for media (BG15z), tiles (BG15za), menu links (BG15zb), tags, comments and profiles (BG11u) | **fit as planned** | They stage the originals. T6 stages the translations of every kind at once, so none of these parts should build a translation path. BG11u and T6 may land in either order |
| "Per language aliases on the stage overlay" | **must wait for T6**; it is T7 | The same work, on the translation's version, for every kind |
| Imported items | **changed by T1** | Config import wrote a version for moderated types only |
| Undo for translations alone | **must not be built** on `item_translation` | It would be a history table that T3 throws away. Go back arrives with T4, right after the storage |

## Part plan

Sizes are hours of agent work, by the measure of the plans this one builds on.

1. **T1. Every import keeps a version.** Done (BG167a).
   Scope: config import writes a version for every item it creates or changes,
   and none for an item it does not change; a version, once, for every item
   whose words are not its current version's or that has none.
   Migration: additive, 10,000 items at a time. Waits on: nothing. Used by: T2, T3, T6.
   Tests that fail today, `config_import_revision_test.rs`: importing over an
   article keeps the old words as a version; a stage with a pending change to
   it then reports a conflict; importing the same file twice adds nothing;
   words an old import left without a version survive the next save, and a
   stage's publish over them is a conflict.

2. **T2. One door for translations.** Done (BG167b).
   Scope: every write goes through one function of `ItemService`,
   `write_translation` (screens, host functions, config import, demo generator,
   clone); one overlay for every reader, `content::translation::overlay`, with
   its title and its fields as parts for a reader that has only one of them;
   `standalone_predicate()` and its guard test. What is stored and what is shown
   do not change.
   Migration: none. Waits on: T1. Used by: all later parts.
   Tests that fail today, `translation_one_door_test.rs`: a config import of a
   translation is refused what the screen is refused (a comment's, the item's
   own language, words without a title) and fires `tap_item_update` for one it
   changed; `translation_guard_test.rs`: no handwritten `kind <> 1` and no
   second writer of the table.

3. **T3. Translations move into items.** Done, in three pull requests of one
   release: the kind, the access step with its Lean model and the indexes
   (BG167c1); deletion, stage moves and undo for hosted items (BG167c2); then
   the move, the readers and the view (BG167c3).
   Scope: [the translation item](#the-translation-item) and
   [Upgrades](#upgrades); `settings.translatable` and the rule about shared
   fields; `_words`, for links; Remove as a version with status 0; `source_revision_id`; `domain rewrite-links`;
   deletion, erasure, retention, export and undo of a deleted item; the
   conflict of a staged deletion with a translation changed since. Saving in a
   stage a translation of a Live item stays refused, and saving publishes, as
   today. The translations of an item that is new on a stage have no review
   entry of their own yet: they are reviewed, published, discarded and undone
   inside the entry of their original, as their rows are today.
   Migration: `_incompatible_`, with downtime. Waits on: T1, T2. Used by: all
   later parts.
   Screenshots: the field form with the setting.
   Tests that fail today, `translation_items_test.rs`,
   `translation_move_test.rs`: a second save keeps the first words as a
   version; two first saves at once give one item with two versions; deleting
   an item removes its words in every language; erasing a translator keeps the
   translations; each listing of the kinds test leaves translations out; the
   move keeps every row with all its words, counted; a write to the view is
   refused; undoing a deletion brings the translations back with their
   versions; a price changed on the original shows in every language, and a
   photo that differed before the move still does; a config import cannot turn
   the setting off over it; an item that is new on a stage publishes with its
   translations whichever row comes first; a translation saved on Live after a
   stage recorded the original's deletion is a conflict; the plugin
   uninstalls and the words stay. The statement counts of the item and gather pages do not change.

4. **T4. History and go back, for each language.** Done.
   Scope: a Versions tab for each translation, with the list, the comparison
   and "go back" that items have; Delete for good; the
   note that the original changed since. For every kind that can be translated
   on that day.
   Migration: none. Waits on: T3. Used by: T5, T6, T7, T11.
   Screenshots: the version list, a comparison, the confirmation, the note.
   Tests that fail today, `translation_history_test.rs`: go back in Italian
   changes no other language; a removed language comes back; a translator
   without the right to edit the original can go back in a translation of
   content.

5. **T5. Drafts and review for translations.** Done.
   Scope: a published box on the translation form; for a moderated type its
   workflow, with states, transitions and the moderated content list, which
   shows the language.
   Migration: none (the columns exist). Waits on: T4. Used by: T6, T11.
   Screenshots: the form, the moderated list.
   Tests that fail today, `translation_moderation_test.rs`: a translator's
   draft is not public; the published words stay up while it waits; an English
   draft and an Italian fix do not touch each other. Besides: who may not publish
   does so by no route; a removal, an import, a moved site and retention leave a
   draft waiting; a state that only a translation holds is not dropped from its
   workflow.

6. **T6. Translations on stages.**
   Scope: saving, removing and starting a language in a stage; review entries
   for each language, grouped by item (an entry of T3 that carries its
   languages is still read, so older undo records work); `hold`, for every kind of entry;
   publish, discard and undo; listings read in a stage; the rows of
   `stage_retired_copy_translation`.
   Migration: additive, moves those rows. Waits on: T5. Used by: T7, T11.
   Screenshots: the translate screen in a stage, the review with languages,
   the hold choice.
   Tests that fail today, `stage_translation_test.rs`: each case of
   [the stage examples](#on-a-stage-one-language-or-all-of-them), and both
   orders of two stages starting one language.

7. **T7. An address for each language.**
   Scope: the address on the translation's version; on Live and in a stage; go
   back restores it; automatic redirects; the language switcher and
   `hreflang` read it.
   Migration: additive, links the rows to their versions. Waits on: BG15x, T6.
   Used by: T9, T11.
   Screenshots: the address field on the translation form, the switcher.
   Tests that fail today, `translation_alias_test.rs`: going back restores the
   Italian address and leaves the English one; a stage's address does not
   answer on Live; two items cannot claim one.

8. **T8. Page builder words by block.**
   Scope: `_words` for the page builder, `Blocks` and `Compound`, whose files
   `translation_shows` has to open then (it opens none of `_words`, which holds titles); an id for
   each block or part that has none, made from its type and content (and its
   number among equals), so that an old version read again, or a draft made
   before T8, gives the same block the same id and never another's words; a
   form that shows the words of each block beside the original's. A
   translation that already holds a whole layout keeps it and is shown as "own
   layout", which stays a valid choice.
   Migration: none; a block gets its id when its page is saved. Waits on: T3,
   T4. Used by: T9.
   Screenshots: the form, a page in two languages.
   Tests that fail today, `page_builder_translation_test.rs`: a photo changed
   on the original changes in every language; a block that moves keeps its
   words; a block that is deleted and put back by going back has its words; so
   does one in a version older than the ids.

9. **T9. Search in every language.**
   Scope: search vectors for translations in their language's configuration; a
   result is the original, once, at its address in that language; a Pagefind
   page for each language.
   Migration: additive, one index. Waits on: T3, T7, T8. Used by: nothing
   later.
   Screenshots: a search in Italian.
   Tests that fail today, `search_translation_test.rs`: an Italian word finds
   the item, once; an unpublished translation is not found.

10. **T10. Translations in `trovato import`.** Done.
    Scope: a `translation` record, with versions if the source has them: `revision`
    records that name the translation.
    Migration: none. Waits on: T3. Used by: importers.
    Tests that fail today, `import_translation_test.rs`: a file with an item
    and two languages imports, and importing it again changes nothing. Besides: a
    `delete` of an item that names a translation deleted its words for good, and is
    refused.

11. **T11. The Translate tab on every kind.** Done for content, media, tiles and
    menu links; tags and profiles are still to do.
    Scope: media, tiles, menu links, tags and profiles, each when its own move
    has landed. One screen, used by all.
    Migration: none. Waits on: T4 and the move of the kind. Used by: nothing
    later.
    Screenshots: the tab on each kind.
    Tests that fail today, `translation_kinds_test.rs`: for each kind, who may
    edit it may translate it and go back, and who may only see it may not.
    As built: the addresses stay `/admin/content/{id}/translate` for every kind.
    What a kind adds is where its screens belong (`routes::translation_home`): the
    page the navigation marks, and the form of the original that the links lead
    back to. The tab is on the edit form of content, of media (both forms) and of
    tiles, and beside the item in the media library and the list of tiles. The form
    names what is the same in every language, so that nobody looks for it there.
    A page did not show the words of a media item: its name, alternative text and
    transcript came from the original in every language. They are laid over it now by
    the overlay function, in the statement that reads the page's media
    (`content::media_load`), and the alternative text of a `File` field in the one
    that reads its files. Nor did a page show the words of a tile: it reads its tiles
    in their own words, and the reader that knew translations drew no page. The one
    statement of a page's tiles brings them now (`TileService::of_page`). No page
    runs a statement more (`the_words_of_media_and_tiles_cost_no_statement`). A page
    in another language ran one more already, for the address after the language, and
    an item's page another, for the item's own words.
    Still to do:
    - **Menu links** have the screen, its access and their place in the admin, and
      no tab: the menu screens and every page read the `menu_link` table until its
      rows become items (BG15 part 20). That part adds the link to
      `languages_path` beside each row, and the menus of
      `menu::item_links` show the translated text already.
    - **Tags** wait for their move (BG11 part 13). It gives them a line in
      `translation_home::Home::of`, and a tab on the form of a term.
    - **Profiles** are items (BG11 part 14), and their fields can be translated: a
      translation follows its profile's access and is deleted with it. No screen
      offers it yet.
    - Comments and form submissions are never translated.

| Part | Size | Before 1.0.0 | Why | Waits on |
|---|---|---|---|---|
| T1 every import keeps a version | 1.75 h | no | a fix, not a break; first because T3 stands on it | nothing |
| T2 one door | 1.5 h | no, by itself | changes nothing a site can see; but T3 waits on it | T1 |
| T3 the move | 3 × 1.75 h | **yes** | an incompatible migration, a table becomes a view, and a shared value in a translation stops being stored | T1, T2 |
| T4 history and go back | 1.75 h | no | adds screens; planned for the same release as T3 | T3 |
| T5 drafts and review | 1.75 h | **yes** | on moderated types a save stops publishing at once | T4 |
| T6 stages | 2 × 1.75 h | no | adds what is refused today | T5 |
| T7 addresses | 1.75 h | no | adds | BG15x, T6 |
| T8 page builder words | 1.75 h | no | adds | T3, T4 |
| T9 search | 1.75 h | no | adds | T3, T7, T8 |
| T10 import record | 1 h | no | adds | T3 |
| T11 every kind | 1.5 h | no | adds | T4, each kind's move |

About 22 hours. T1 to T4 give an owner the history and go back. After T4, T5,
T8 and T10 can run beside each other.

## Where each requirement is answered

| Question | Where |
|---|---|
| Kind, language, link to the original | [Shape](#shape) |
| One translation per item and language in each stage | [One per language, in every stage](#one-per-language-in-every-stage) |
| Which fields it holds; shared facts stay on the original | [Which fields it holds](#which-fields-it-holds) |
| Never an extra page in lists, gathers, search, counts, sitemap, admin | [Listings, search, counts and the sitemap](#listings-search-counts-and-the-sitemap), [Statements that would show a translation as an extra page](#statements-that-would-show-a-translation-as-an-extra-page) |
| What `item_translation` becomes | [What `item_translation` becomes](#what-item_translation-becomes) |
| How existing translations and retired copies move | [Upgrades](#upgrades) |
| How it differs from a comment | [Shape](#shape) |
| Why the two other shapes lost | [The two shapes we rejected](#the-two-shapes-we-rejected) |
| An Italian fix beside an English draft or a stage's change | [An Italian fix while something else is unfinished](#an-italian-fix-while-something-else-is-unfinished) |
| Going back in one language | [Going back in one language](#going-back-in-one-language) |
| Staging, reviewing, publishing, discarding, undoing one or all | [On a stage](#on-a-stage-one-language-or-all-of-them) |
| Moderation, field access, who may translate each kind | [Who may do what](#who-may-do-what) |
| An address per language that belongs to a version | [An address for each language](#an-address-for-each-language) |
| Deleting an item, a version, an account; retention | [Deleting things](#deleting-things) |
| Rows, bytes and statements at 100,000,000 items in 5 languages | [Cost at scale](#cost-at-scale) |
| What stays the same for plugins | [Plugin API compatibility](#plugin-api-compatibility) |

## What each part leaves for the next

What a part builds, and what the later parts do with it.

| Part | Builds | What later parts do with it |
|---|---|---|
| T1 | a version for every import | T3 relies on it for history, T6 for conflicts |
| T2 | the one write function, the overlay function, the two predicates | T3 changes where the function writes and adds the rule about shared fields; T5 and T6 add a state and a stage to it; T8 adds blocks to the overlay; T9 uses the predicate |
| T3 | the kind, the unique index, the access step, `settings.translatable`, `_words`, `source_revision_id`, the view | T4 to T11 use them as they are; T6 gives a language an entry of its own beside its original's; T8 adds blocks to `_words` |
| T4 | the version screens (`routes::item::History`), `Source` on a write of a translation, `content/translation_history.rs` | T5 adds states to them, T6 the stage's versions, T7 the address, T11 shows them on more kinds |
| T5 | drafts and states: `content/translation_drafts.rs` (`Asked`, `decide`, `InWork`), the tools `item_translation_save` and `item_translation_remove`, the rows of the moderated list | T6 carries them on a stage, T11 on more kinds |
| T6 | stage entries for a language, `hold` | T7 adds the address to the entry, T11 more kinds |
| T7 | an address on a translation's version | T9 links results to it, T11 uses it for media and tags with a page |
| T8 | words by block | T9 searches them |
| T10 | the `translation` record (`import/translation.rs`), `Recorded` and `Past` on a write of a translation | T6 says what a record does on a stage, which T10 refuses; T7 adds the address to the record; T8 checks and takes the words by block of a record |
| T9, T11 | search, screens | nothing follows |

Two things that exist today end: the `item_translation` table (T3, into the
view) and `stage_retired_copy_translation` (T6). Neither is built by this plan.
