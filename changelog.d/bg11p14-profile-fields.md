A site chooses who sees each field of its people's profiles: everybody, members, or only the person and holders of `administer users`. Every field starts as the last.

The choice holds on pages, in listings with their filters, order and counts, in the API and MCP, and in other sites' listings, where a profile's fields stay hidden. A plugin can hide a field, not open it.

A listing of people cannot filter or sort by a link to an item of the site, as it cannot for comments: who may open the item is not asked there. What people said in a field that was deleted from the profiles is shown to nobody.

Who is refused a profile field by its access limit or by a plugin, a holder of `administer users` too, can no longer filter, sort or count people by it.

A listing of translations of every type that filters or sorts by a field looks up what each row translates: about 140 ms more for each such query of 100,000 translations. A listing of one content type is as fast as before.

A person's page shows their profile, and `/user/profile` edits it together with the account, in one save, and says under each field who sees it.

A profile takes no new Media field for now: who may open a file does not follow a profile yet.

Plugins can no longer mail a member who turned off "Notify me by email".

A config export carries the profile type, with its fields and who sees them.

The profile type has no search settings page any more, as no profile is searched.

The sections of a field that a program posts are stored in the order of their weights, and sections that cannot be read are refused.

The forms an account had open are deleted with the account.
