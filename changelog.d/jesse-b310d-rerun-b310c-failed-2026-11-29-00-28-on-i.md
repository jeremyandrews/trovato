`trovato import` gains a `delete` record: `{"type":"delete","kind":"item","id":"..."}`,
and the same for `comment`, `alias`, `tile`, `file` and `user`. A migration that
reruns could create and change records but never remove one its source had
dropped, so a site that deleted something upstream kept it forever unless an
operator reached for SQL. The new record calls the same kernel path the admin
delete button uses, `Item::delete_in` and its siblings, now reachable inside
the import's own transaction, so a deleted item takes its revisions, comments,
alias and search entry with it exactly as a form delete does. An id a delete
names that is not stored counts as unchanged, so a rerun of the same file is
idempotent, and a delete and a create of the same id in one file are refused.
A `user` delete is refused while anything still authors or owns it, or still
names it in one of the two administrative provenance columns a regular
account delete clears silently, or while it is the site's one remaining
active superuser, rather than silently reattributing content to the
anonymous account, erasing who did an administrative act, or leaving a site
with no administrator, the way every other user delete path can. A
successful one ends the account's sessions and writes its `account.deleted`
event, once the import commits. A `file` delete unregisters the
`file_managed` row in the same transaction as everything else, then removes
the bytes behind it only once that transaction has committed, so a row never
outlives its bytes in a way a rollback could undo, and the bytes never
outlive the row in a way that would serve them to anyone as unmanaged; if
that post-commit cleanup cannot confirm the bytes are gone, the command's
report says so instead of only logging it. `Counts` gains a `deleted` field,
printed per kind in the command's summary.
