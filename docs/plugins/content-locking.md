# Content locking

The `trovato_content_locking` plugin stops two editors from overwriting each
other. The first person to open an item's edit form holds a lock on it. Anyone
else who opens the form sees a warning naming that editor, and a save they make
while the lock is held is refused.

**On by default:** yes. The default applies only when a site first discovers the plugin; turn it on or off at **Plugins** (`/admin/plugins`) or with `trovato plugin enable trovato_content_locking` / `trovato plugin disable trovato_content_locking`.

## Configuring it

There is nothing to configure. The plugin declares a menu entry at
`/admin/config/content-locking`, but nothing serves that address: it answers
404. The timings are fixed in the kernel:

- A lock lasts three minutes. The open edit form renews it once a minute, so it
  lasts as long as the form stays open, up to 24 hours.
- Saving the item releases the lock, and so does leaving the form (closing the
  tab or going to another page).
- A form that cannot say it is leaving (a crashed browser, a lost connection)
  holds the lock until its three minutes run out.

Locks apply to the item edit forms, on the site (`/item/<id>/edit`) and in the
admin. A refused save shows: "Another editor is editing this item. Your changes
were not saved; try again when they have finished, or break their lock."

## Permissions

- `break content lock`: shows a **Break the lock and edit** button on a form
  another editor holds, which takes the lock from them.

## With nothing configured

It works with its built in timings from the moment it is on. An editor alone on
an item sees nothing at all. When the plugin is off, no lock is taken, no
warning is shown, and the last save wins.

An account's locks are included in its data export.

## More

- [Part 4, Step 5: Keep editors from colliding](../tutorial/part-04-editorial-engine.md#content-locking) shows two editors meeting on one item.
