**Breaking change:** a plugin loads only under a name of its own: 2 to 40 lowercase letters, digits and underscores, the same for its directory, its manifest file and the `name` in it, and never one the kernel uses for itself. `UPGRADING.md` lists the names and how to check your plugins first.

**Breaking change:** a plugin whose name starts with `trovato_` or `test_`, or is `ritrovo_importer`, loads only from the first directory of `PLUGINS_DIR`, and two plugins with one name are both refused. The new setting `PLUGIN_OVERRIDES` lists the names another directory may provide; the later directory then wins, as before.

A refused plugin stops neither the server nor another plugin and keeps its status and data. `/admin/plugins` and `trovato plugin list` show why each plugin did not load.

`trovato plugin check` says which plugins would not load, from `PLUGINS_DIR` and `PLUGIN_OVERRIDES` alone, before an upgrade.
