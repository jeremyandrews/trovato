Translations that are items are moved between stages, published, discarded and deleted with the item they are of, and undoing a publish brings them back with every version. A deletion on a stage, or an undo that deletes an item, is in conflict when a translation of the item was added or saved since (`stage::hosted`). No translation is stored as an item yet.
The review of a stage names the translations that go with a new item (`translations`) and with a deletion (`takes_with_translations`).
A plugin that asks whether an item's groups allow an operation gets the original's answer for a translation.
Discarding a new item from a stage is refused when the item, or a translation of it, was saved after the discard was previewed (`DiscardPreview::versions`).
