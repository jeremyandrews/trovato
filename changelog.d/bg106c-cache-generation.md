The field constraints test that needs a stale cached item reads it through an item service of its own, so the item cache clears of another process writing items at the same time no longer empty it.
