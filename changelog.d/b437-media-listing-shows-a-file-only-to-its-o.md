The media browser listed a file to a viewer when they uploaded it or when a
published item on the Live stage referenced it. That stand in for item access
ignored groups, so a file in a private group's item was listed to every signed
in user; ignored the role rule, so a viewer without `access content` still saw
it; and hid the files on an unpublished item from an author who may open that
item. The listing and its count now admit a file the viewer uploaded or one
that an item they may view references, decided in SQL by the rule search
already uses (the stage list, the site rule and the group predicate) on the
stages the request reads. A file whose only visible item a plugin grants is
served but not listed.

A holder of `access files` or `administer files` is now served every file at
`/files/`, as the admin file screens and the media browser already listed every
file to them; before, only an administrator was.
