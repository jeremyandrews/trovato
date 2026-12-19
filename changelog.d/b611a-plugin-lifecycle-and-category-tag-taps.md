Plugins that implement `tap_enable`, `tap_disable`, `tap_uninstall` or the
category tag taps (`tap_categories_term_insert`, `_update`, `_delete`) now
have them called. The root cause: these six taps were in the frozen plugin
contract with no caller in the kernel, so a plugin implementing them was
silently never run.

Enable, disable and uninstall each go through one function per action
(`plugin::lifecycle`), one action per plugin at a time. `tap_enable` runs
after the status becomes enabled, once per site the plugin runs on, and an
`Err` leaves it disabled with the reason shown; `tap_disable` runs before the
status becomes disabled and cannot stop it. New: `trovato plugin uninstall
<name>` and an Uninstall button on `/admin/plugins`, which call
`tap_uninstall`, drop the tables the plugin's migrations created and leave it
installed and disabled. Enabling a plugin now runs its pending migrations and
its first `tap_install` at once. Two cases change a status without calling the
plugin, and say so: a plugin whose files are not found, and a `trovato plugin
disable` run where the plugins cannot be loaded. A starting server now runs
`tap_install` only for the plugins it loaded, leaving the rest to a server
that has them.

The category tag taps run after a tag write commits, with the new SDK type
`TermEventData`; deleting a category or a parent tag announces each tag it
removes or changes.
