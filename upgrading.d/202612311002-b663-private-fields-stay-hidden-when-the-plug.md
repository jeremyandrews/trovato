## A broken field access plugin now hides every field

**Who this affects:** a site with an enabled plugin that does not load, when that plugin
decides who may see fields (it implements `tap_field_access`) or cannot be shown not to.
No other site changes. The two plugins of that kind that ship with Trovato,
`trovato_field_access_ref` and `trovato_record_ref`, are off by default; one of your own
or a third party's may be on.

**What changed:** such a plugin used to be skipped, and the fields it kept private were
shown to everyone. Now, until it loads again, every field of every item is hidden from
everyone but administrators and refused on edit, on each site that runs the plugin.
Titles still show, so the pages stay up with their text missing. The same goes for one
request when the plugin fails while answering it.

- **Before upgrading, find the enabled plugins that do not load.** With the new release's
  image or binary, its `PLUGINS_DIR`, and your database, before any migration:

  ```sh
  trovato plugin list
  ```

  This release's command applies no migration. Look for `enabled, failed to load`; the
  reasons are at the end. Repair each plugin, or turn it off on **Plugins**
  (`/admin/plugins`) of the release you still run, which stops its rules: the fields it
  hid are then shown to whoever may see the content.
- **After upgrading,** the start logs an error for each plugin that hides the fields this
  way, and **Plugins** (`/admin/plugins`) says so at its top. Repair the plugin, or
  disable it, and restart.
- **An enabled plugin whose files are gone** counts too, unless this release has loaded it
  once and stored that it guards nothing. Disable plugins you removed from the disk.
- **The static search index** is not served while such a plugin is missing: search runs on
  the server and finds titles. It is built again in full at the first cron run after the
  repair. Nothing needs to be run by hand, with one exception: if one of these plugins was
  broken under the release before, the index that release built may hold what the plugin
  guards. Once the plugin is repaired, ask for a full rebuild with `trovato search rebuild`
  and let cron run.
- **Migration.** One nullable column is added to `plugin_status` and one small table,
  `search_index_incomplete`. The release before works with both.
