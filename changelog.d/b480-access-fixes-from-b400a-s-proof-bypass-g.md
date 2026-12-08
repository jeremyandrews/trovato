Holders of `bypass group access` keep what group roles grant them. The
permission used to skip group rules entirely, so a viewer whose only way to an
item was a group role (an active member whose insider role grants `view
unpublished content`, say, on an unpublished item in that group) lost it on
being given the permission. It now drops a group's Deny and keeps its Allow:
the site rules decide what no group allows, and what a group allows stays
allowed. Site administrators and background jobs are unchanged, and listings
(search, Gather, the REST lists) give the same answers as the item check.

An item that is itself a group, listed as content in a private group, is now
hidden from that group's outsiders, pending and invited members, as any other
item in it is: unless another group it is listed in allows them, or they hold
`bypass group access`. It used to be decided by its own type alone, so a published
group whose own type did not govern `view` was shown to anyone holding `access
content`. Its own active members are exempt from the enclosing group's Deny.
The kernel already refuses to save a group type that lists another group type
as content, so a site configured through it never had such an item; the rule
now hides one all the same. The group information and member list a plugin
reads (`group-info`, `group-members`) follow the same decision.

Both follow from one principle, which the Lean model of the access rule now
proves: an exemption from group rules drops a group's Deny but never its Allow,
and a viewer no exemption reaches sees an item listed in governing groups only
when one of them allows it (a private one only to its active members), or when
the item is a group they are an active member of. Adding a permission, `bypass
group access` included, never takes access away.
