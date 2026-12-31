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
  **Name**, **Description**, **URL slug**, **Weight** and **Parent tag**. Each
  tag has its own edit and delete forms.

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
