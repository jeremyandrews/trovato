**Breaking:** a translation of an item whose type has moderation goes through the type's workflow. Saving it does not publish it at once, on the screen, with a tool or from a plugin's `save-translation`: a first translation is a draft until somebody publishes it. Translations that exist stay published. A translator needs a transition of the workflow, such as `use editorial transition create_new_draft`, besides `translate content`; `UPGRADING.md` says how to find who does.

A translation can wait as a draft while visitors keep the published words. On a type without moderation the translate form has a box, **Published**; saving with it ticked publishes, as before. A plugin's save publishes too, except when such a draft waits: it goes on with the draft, and nothing is published until somebody publishes it.

**Moderated content** lists the translations that wait, with their language, and leads to them. The versions of a language show their states, and going back follows the workflow.

Saving a translation is refused once, and shows the typed words again, when somebody else has saved a draft since the form was opened, a first one too, or has taken the translation off the site.

The tools `item_translation_save` and `item_translation_remove` do the same for agents.

A draft that waits beside published content no longer expires with the old versions, on items too, and undoing the publish of a deletion brings it back however old it is.

`trovato domain rewrite-links --apply` rewrites the links in a draft that waits, and leaves it waiting, on items too. The draft was put behind the rewritten version. An address that only such a draft holds is found, counted and rewritten in the draft alone.

A config import is refused when it drops a workflow state that only a translation holds.
