# Redirects

The `trovato_redirects` plugin sends a visitor who asks for an old address to
the new one. Each redirect maps a source path to a destination, with the HTTP
status to answer. A site wants it whenever an address changes, so that links in
search engines, mail and other sites keep working.

**On by default:** yes. The default applies only when a site first discovers the plugin; turn it on or off at **Plugins** (`/admin/plugins`) or with `trovato plugin enable trovato_redirects` / `trovato plugin disable trovato_redirects`.

## Configuring it

All of it is in **Configuration, Redirects** (`/admin/config/redirects`):

- The list, with **Add redirect**, and **Edit** and **Delete** beside each row.
- The add and edit form (`/admin/config/redirects/add`,
  `/admin/config/redirects/<id>/edit`):
  - **Source path**: the old address. A source with a query string matches only
    that query; a source without one matches the path with any query.
  - **Destination**: a path on the site or an `http(s)` URL.
  - **Redirect type**: 301, 302, 303, 307 or 308.
  - **Language**: blank matches every language.

A redirect that would make a loop is refused, and so is a source on a kernel
path: the account pages under `/user` (such as `/user/login`) and anything under
`/admin`, `/api`, `/static`, `/files`, `/search` and the kernel's other system
prefixes. **Reports, Page not found**
(`/admin/reports/page-not-found`) offers a **Create redirect** link on each row
while the plugin is on, with the broken path filled in. The same redirects are
in the JSON API under `/api/v1/redirects` and `/api/v1/redirect`, and
`trovato config export` and `config import` carry them.

The manifest used to describe "automatic alias-change tracking", but nothing
in this checkout does that: changing an item's alias leaves no redirect behind,
and the old address answers 404 until you add one.

A source is stored without a trailing slash (the root aside): `/old/` is kept
as `/old`, and a request for `/old/` finds it.

## Where the redirects are stored

The `redirect` table is the kernel's: its migrations make it whether or not
the plugin has ever been on, and the plugin's own migrations find it there. The
plugin serves what the table holds, and gives it its screens, permissions and
role. `trovato import` stores redirects on a site without the plugin and warns
that none of them is served until the plugin is enabled.

A redirect may also send to an item rather than a path (`target_item_id`,
written by `trovato import` and config import for now, with no field on the
form): it answers the item's current alias, follows a change of it, answers
404 to a visitor who may not view the item, and is deleted with the item. The
list shows such a redirect's destination as `/item/<id>`.

## Permissions

- `view redirects`: open the redirect list.
- `administer redirects`: add, edit and delete redirects, and see the **Create
  redirect** links on the Page not found report.

The plugin also adds a `redirect_admin` role holding both.

## With nothing configured

Nothing is visible. With no redirects, every request goes on to the page it
asked for as before. When the plugin is off, the stored redirects are kept but
not followed, and the redirect screens answer 404.

## More

- [Part 8: When an address changes](../tutorial/part-08-production-ready.md#when-an-address-changes) changes an alias and adds the redirect for it.
