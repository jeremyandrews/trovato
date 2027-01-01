# Categories

The `trovato_categories` plugin turns on the screens for categories and their
tags. A category is a named list of tags, flat or in a hierarchy, that items are
filed under through a tag field, such as the **Tags** field of blog posts. The categories
themselves, and the service that stores them, are the kernel's; this plugin
switches on the admin screens, the JSON API and the `/topics` page.

**On by default:** yes. The default applies only when a site first discovers the plugin; turn it on or off at **Plugins** (`/admin/plugins`) or with `trovato plugin enable trovato_categories` / `trovato plugin disable trovato_categories`.

## Configuring it

All of it is under **Structure, Categories** (`/admin/structure/categories`):

- **Add category** (`/admin/structure/categories/add`): **Machine name**,
  **Name**, **Description**, and **Hierarchy type** (whether tags can have
  parent tags). Each category has **Edit** and **Delete**.
- A category's tags (`/admin/structure/categories/<id>/tags`), with **Add tag**:
  **Name**, **Description**, **URL slug**, **Weight** and **Parent tag**, then
  every field the category's tag type adds. Each tag has its own edit and delete
  forms, and its edit form a **Revisions** button: every save is a revision.
  The workflow stages, in the **Stages** category, are no tag items: their forms
  have no added fields and no revisions.
- A tag can have more parents than the **Parent tag** selector shows, and a parent
  in another category, kept from before tags were items. The selector shows the
  first; left at it, a save keeps every parent the tag has. Choosing another
  parent replaces them all with it.

### Fields of your own on tags

A tag is an item of the category's tag type, `tag` unless the category names
another. Add a field to that type as to any other, at **Structure, Content
types**, **Manage fields** of the type (`/admin/structure/types/tag/fields`), with
its constraints and rules. The tag form shows it below **Weight** as the item form
does, a Media field with the media you may choose, checks it as every item form
does and saves it with the tag. A field of several values has no **Add another**
button here: the form shows its values and an empty slot while it has room, and
each save gives it one more. A value the field refuses is
shown again beside it, with nothing saved. A field some editors may not change
is shown to them disabled, and one they may not see is left off.

A tag's address as an item, `/item/<id>`, leads to its page, the gather route that
serves its category's tags by slug. A tag with no such page leads to its
category's tag list, for whoever may open that list; anyone else gets a 404, as
before.

A tag's config file (`trovato config export`) holds the values of those fields
under `fields`, and only when the tag has any, so every other tag's file is as it
was. Importing a file with `fields` sets them, all of them, checked as a save on
the form checks them: a value the field refuses fails the import, and nothing is
written. A file without the key leaves the tag's stored values alone.

`/topics` lists the tags of the **Topics** category that have a URL slug, in
alphabetical order, each linked to `/topics/<slug>`. Nothing in the kernel or
this plugin serves `/topics/<slug>`: give a gather that route if you want those
links to lead somewhere. The same
categories and tags are in the JSON API under `/api/v1/categories`,
`/api/v1/category` and `/api/v1/tag`.

The plugin's own menu entries name `/admin/categories` and
`/admin/categories/:id/terms`; those addresses are not served. Use the
`/admin/structure/categories` screens above.

## Several sites on one install

Every site has its own categories, and its owner looks after them under
**Structure, Categories** on the site's own address:

- A new site starts with its own **Tags**, **Topics** and **Stages**, with the
  names they have on the main site then, and no tags.
- The owner may rename, describe, reorder (**Weight**, lower first) and delete any
  of them but **Stages**, and add new ones. No other site sees the change, the
  main site included, and what the main site changes reaches no other site.
- **Stages** holds the workflow stages, which are the main site's. On a site it
  can be read and not changed.
- Two sites may have a category of the same machine name, and a tag of the same
  URL slug in it: each site's pages, lists, forms and search show its own.
- Deleting a category deletes the tags that site has in it, and no other site's.

The operator gives a site a copy of any other category of the main site, without
its tags, with `trovato site adopt-template <site> category <machine name>`
([hosting several sites](../deployment/hosted-tenancy.md#a-sites-categories)).

## Permissions

- `administer categories`: everything, every category included.
- `create category terms`: add tags to the site's own categories.
- `edit category terms`: edit those tags.
- `delete category terms`: delete those tags.

Any of the four opens the category list. The three tag permissions do not reach
the **Stages** category, which belongs to the stage screens, nor a category a
plugin owns. The plugin also adds a `category_admin` role holding all four.

## With nothing configured

It works at once. The kernel already has a **Tags** and a **Topics** category,
both empty. `/topics` shows an empty grid until Topics has tags. When the plugin
is off, the categories and tags stay and items keep their tags, but the screens,
the API and `/topics` answer 404.

## More

- [Part 2: Ritrovo arrives](../tutorial/part-02-ritrovo-importer.md) shows the topics an importer files conferences under.
- [Blog posts](blog-posts.md) are filed under the **Tags** category.
