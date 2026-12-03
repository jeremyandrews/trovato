Design docs under `docs/design/` describe Trovato in its own terms. An
earlier pass had run a word swap (Views to Gather, node to item, hook to
tap, module to plugin) over sentences describing Drupal itself, so the docs
read as if Drupal invented Trovato's own names and model. Those sentences now
describe what Trovato does, and `Terminology.md` is a plain glossary of
Trovato's terms with no Drupal column.
The plugin design's `RequestState` example, the item access order and who
may see an unpublished item, the category hierarchy entry and the Form API's
scope now match what the kernel does.
