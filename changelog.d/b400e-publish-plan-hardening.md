**Stage publish: a few more cases where the plan now does what the editor
chose.** A staged alias set to Skip stays on its stage even when the same
publish deletes the item it points at; it used to be deleted with the item.
A staged menu link under a staged parent that is held back (its item is not
going to Live) now stays on the stage with its parent, where it used to
reach Live under a parent that was not there; parents move before their
children. An alias or menu link to `/item/` followed by the UUID in capitals,
or without hyphens, is recognised as pointing at that item, so it is held
back when the item is not going to Live and removed when the item is
deleted, like the lower case form. A Live edit in the same second as the
staging is reported as a conflict. A stage deletion record whose id is not a
UUID now fails the publish and stays recorded instead of being quietly
dropped. Conflict detection and the publish itself no longer scan the stage
once per entity, so large stages plan in time proportional to their size.
