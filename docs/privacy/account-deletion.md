# Deleting an account

Choose **Delete my account** on your profile and verify your identity. The confirmation shows how many items, comments and uploaded files are affected. Administrators can see the same counts before deleting an account from the people page.

Deletion removes your items, their revisions and all comments on them, including other people's comments. On surviving items, deletion removes your comments or leaves an empty “Comment deleted” placeholder so replies stay in their thread. Your revisions on surviving items remain in their history under the anonymous author. Uploaded files are removed even when another person used one in an item. Pending storage removals are retried. Sessions and credentials are revoked.

The network administrator chooses how the site handles plugin audit records under **Site settings → Plugin audit records after account deletion**. The default, `pseudonymize`, removes the account name and uses a keyed identifier for incident tracing. The `erase` setting removes plugin audit events about the account. The security event recording that deletion took place is kept under its hashed subject.

Pseudonymized records remain personal data and are subject to retention limits. Network and information security can be a legitimate interest under Article 6(1)(f) and Recital 49, subject to necessity and balancing against individual rights. Article 17(3)(e) permits retention to the extent necessary to establish, exercise or defend legal claims. These grounds depend on the site's circumstances. [General Data Protection Regulation](https://eur-lex.europa.eu/eli/reg/2016/679/oj/eng)
