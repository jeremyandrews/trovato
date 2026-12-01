The item form's menu settings no longer change links they should not. The
save acted on whatever link to the item it found, and only logged a write it
could not make:

- A link added while the form was open, or one the form could not read, was
  removed by the form's unchecked box. The form now names the link it showed,
  and the save changes only that one; a form that cannot read the menus
  offers no menu settings.
- Moving the link to the other menu left the links under it behind, drawn at
  the top of the old menu. They now move with it.
- A staged item's new link was created on Live, ahead of the item. It is now
  created on the item's stage and goes live with it.
- A parent that is no longer valid (deleted while the form was open, or the
  link's own branch) put the link at the top of its menu. The link is now
  left as it was.
- In all of these, and when a write fails (a move into a menu that already
  has a link to the item), the page the editor lands on says the menu link
  was not changed.
- An unchanged link is not rewritten, so an ordinary edit does not refresh
  the site's menus.
- The parent select lists each menu as the menu admin does, in tree order and
  indented by depth.
