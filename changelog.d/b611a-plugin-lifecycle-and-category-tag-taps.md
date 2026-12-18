Plugins that implement `tap_enable`, `tap_disable`, `tap_uninstall` or the
category tag taps (`tap_categories_term_insert`, `_update`, `_delete`) now
have them called. The root cause: these six taps were in the frozen plugin
contract with no caller in the kernel, so a plugin implementing them was
silently never run: it could not set up on enable, stop its work on disable
or clean up on uninstall, and an index it kept of tags went stale on every
tag edit.

Every enable, disable and uninstall now goes through one function each
(`plugin::lifecycle`): the plugin admin, `trovato plugin install|enable|disable`,
`trovato site plugin enable|disable`, the network admin's site screen, a
site's own plugin screen and a config import that switches a plugin.
`tap_enable` runs after the status becomes enabled (after `tap_install` on a
first enable, which now runs at the enable rather than at the next start),
once on each site the plugin runs on; an `Err` leaves the plugin disabled
and shows the reason. `tap_disable` runs before the status becomes disabled;
an `Err` is shown and the plugin is disabled anyway. New: `trovato plugin
uninstall <name>` and an Uninstall button on `/admin/plugins` for a disabled
plugin (it asks first), which call `tap_uninstall` once, then drop the tables
the plugin's migrations created and forget its migrations and status;
refused while the plugin is enabled. Enabling a plugin now also runs its
pending migrations.

The category tag taps run after a tag write commits, from every writer (the
categories admin, `/api/v1/tag`, config import, the workflow stages), with
the new SDK type `TermEventData` (`id`, `category`, `label`, `description`,
`slug`, `parent_ids`, `weight`, `tenant`); a delete passes the tag's id. A
write that rolled back calls nothing, and no page view runs anything new.
