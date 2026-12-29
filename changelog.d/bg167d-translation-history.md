Each language of an item has its history, under **Revisions** on its translate screen: the list of its versions, a comparison, one version as a page, and **Revert**. Going back in one language makes a new version with the old words and changes no other language, and it brings a removed language back. Whoever may translate the item may do it.
**Delete for good** on the translate screen deletes one language with every version of it. A page asks first, and says how many versions go and which stages hold one. It needs the right to delete the item. Nothing is deleted when the translation was saved again after that page was shown.
The translate screens say when the words of the original changed since a translation was saved, and which. If the translation still fits, save it as it is: the note goes away.
An item's **Revisions** say at each version which other languages going back to it would change, and in which fields.
The tools `item_translation_revert` and `item_translation_delete` do the same for agents.
`/item/{id}/revisions` and the pages under it answer 404 to the id of a translation. They showed its stored words, judged by rules that are not the original's.
The translate screens and their messages name a language by its name: Italian, not it.
