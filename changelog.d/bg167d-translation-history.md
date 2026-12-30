Each language of an item has its history, under **Revisions** on its translate screen: the list of its versions, a comparison, one version as a page, and **Revert**. Going back in one language makes a new version with the old words and changes no other language, and it brings a removed language back. Whoever may translate the item may do it.
**Delete for good** on the translate screen deletes one language with every version of it. A page asks first, and says how many versions go and which stages hold one. It needs the right to delete the item. Nothing is deleted when there are other versions by then than the page counted.
The translate screens say when the words of the original changed since a translation was saved, and which. If the translation still fits, save it as it is: the note goes away. A change of a field that the translator may not view stays noted for those who may. When the version of the original that a translation was written from is no longer kept, the screens say that it is not known whether the original changed.
An item's **Revisions** say at each version which other languages going back to it would change, and in which fields. So does the description of the tool `item_revert`.
The tools `item_translation_revert` and `item_translation_delete` do the same for agents. A deletion names the newest version and how many there are, and deletes nothing when that is no longer so.
The translate form showed a translator the stored words of a field they may not view. It has no box for such a field now, and a save keeps its words.
Saving the translate form dropped the title a language had for a link whose title the original no longer has. It is kept.
`trovato domain rewrite-links --apply` leaves a translation up to date with its item when it was, and does not tell translators that the original changed.
The buttons of forms that remove or delete something have the color of the other destructive buttons.
`/item/{id}/revisions` and the pages under it answer 404 to the id of a translation. They showed its stored words, judged by rules that are not the original's.
The translate screens and their messages name a language by its name: Italian, not it.
