# Deleting an account

Choose **Delete my account** on your profile and verify your identity. The confirmation shows how many items, comments and uploaded files are affected. Administrators can see the same counts before deleting an account from the people page.

Deletion removes your items, their revisions and all comments on them, including other people's comments. On surviving items, deletion removes your comments or leaves an empty “Comment deleted” placeholder so replies stay in their thread. Your revisions on surviving items remain in their history under the anonymous author. Uploaded files are removed even when another person used one in an item. Pending storage removals are retried. A file the store does not hold stays pending, is refused if anyone asks for it, and is looked for once a day, because a server or command with other storage settings may be the one that cannot see it. Sessions and credentials are revoked.

The network administrator chooses how the site handles plugin audit records under **Site settings → Plugin audit records after account deletion**. The default, `pseudonymize`, removes the account name and uses a keyed identifier for incident tracing. The `erase` setting removes plugin audit events about the account. The security event recording that deletion took place is kept under its hashed subject.

Pseudonymized records remain personal data and are subject to retention limits. Network and information security can be a legitimate interest under Article 6(1)(f) and Recital 49, subject to necessity and balancing against individual rights. Article 17(3)(e) permits retention to the extent necessary to establish, exercise or defend legal claims. These grounds depend on the site's circumstances. [General Data Protection Regulation](https://eur-lex.europa.eu/eli/reg/2016/679/oj/eng)

How long the rest of the site's personal data is kept, and why a backup taken before the deletion still holds the account until it expires, is in [Data retention](../deployment/data-retention.md). Deleting an account appends its id, and nothing else, to an erasure ledger, so an operator who restores an old backup can erase the account again with `trovato user replay-erasures`.

An export of a listing that somebody asked for before the deletion can still be downloaded, once and for 24 hours at most, with what the person who asked could see then. The input of a recorded tool call keeps the account's id, where it was named, and what other people typed, and the log of pages not found keeps an address with the account's name in it, each until its retention ends.

## Keeping your writing without your name

The delete form has a box, unticked by default and never remembered, labelled "Keep my posts and comments on the site, without my name". Ticked, the items and comments you wrote stay under the anonymous author instead of being deleted. Files attached to a released item are kept with it. Your other files are deleted as above. Your revisions on a released item pass to the anonymous author too. The confirmation screen first splits the counts: what would be released, and what is still deleted because its content type forbids release, with the type named. Administrators see the same box and counts when deleting an account for someone.

A site builder can forbid release for a content type: untick **Allow release as anonymous** under Publishing options on the content type form (the setting `allow_anonymous_release`, on by default, is exported and imported with the type). Forbidding always wins: an item of a forbidding type that you own is deleted, and your comments on any item of that type are deleted, even when you tick the box.

Released items and comments keep nothing from the account in kernel columns. Their author shows as the anonymous author in item pages, feeds, revision history and search, and released items are queued to be reindexed. The `account.deleted` security event records `anonymous_release_opt_in`, `items_released` and `comments_released`. Text a person typed into the content itself is not altered.

## For plugin and kernel authors

Whether one item may be released is answered by `anonymous_release_allowed` in `crates/kernel/src/services/anonymous_release.rs`, which returns `Decision::Allowed` or `Decision::Forbidden { by, reason }`. Sources are the content type setting and every registered `AnonymousReleasePolicy` (reached as `state.users().release_policies()`); any `Forbidden` wins. No provider is registered today. The group feature will register one that answers for items in a group. The trait is kernel side for now; plugins have no tap for it.
