### Changed

- The redirects listing (`/admin/config/redirects`) pages like every other
  admin listing: the shared pager from `admin/macros/list.html`, the shared
  page size (`admin_list::PER_PAGE`), and a pager that keeps the page's other
  parameters. Its old pager macro, `admin/macros/pager.html`, which nothing
  else used, is gone.

  An audit of every admin listing found the rest already on the pattern:
  content, people, comments, URL aliases, media, files, categories, tags,
  menus and their links, tiles, gathers, the audit log, the recent log and
  timers page with the shared pager and page size, and every delete on them
  goes to a confirmation page. The admin tables without a pager are bounded by
  what they list (languages, roles, stages, text formats, plugins, a content
  type's fields, an item's translations, a person's sessions and AI budget
  overrides).
