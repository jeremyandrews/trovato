# Field rules in the admin

A site builder sets every rule a field or a content type can hold on the
admin forms, without code. The rules are the ones the kernel judges on every
write (the item form, the JSON API, MCP, a plugin's `save-item`, `trovato
import` and config import), with the same message on each path; see
[the content model](../design/Design-Content-Model.md) for how they are
judged.

## On a field

Structure, Content types, Manage fields, Edit on a field
(`/admin/structure/types/{type}/fields/{field}/edit`). Under "Rules for the
value" the form offers only the rules the field's type can hold:

| Control | Field types | Stored as |
|---|---|---|
| Shortest value, Longest value, in characters | Text, Long text (the text, not its markup), Email, Link (the address), Telephone | `min_length`, `max_length` |
| Smallest value, Largest value (Earliest date, Latest date for a date) | Integer, Float, Date | `min`, `max`, inclusive |
| Pattern the value matches | Text, Email, Telephone, Link | `pattern`, a regular expression the whole value matches, at most 1024 bytes |
| Allowed values, one per line | Text, Integer | `allowed_values` |

"Required" is above them, as before. A List field keeps its own list of
allowed values. An empty control removes that rule. A value the kernel cannot
use (a pattern that is not a regular expression, a minimum above the maximum,
a length that is not a whole number) is refused beside its control, with what
was typed still in it, and nothing is saved.

A rule that items already stored break is set all the same. The field form
then says how many items hold a value it now refuses. Those items keep their
values, and an edit that leaves the value as it is still saves; an edit that
changes it must meet the rule.

### No two items may have the same value

A Text, Email, Integer, Link, Telephone or Date field has the box "No two items may have
the same value" (stored as `unique`). A Text field has "Ignore upper and lower case"
under it: with both ticked, `Red` and `red` are the same value. A save of an item with a
value another item of the type has is then refused beside the field. Each site's items
are compared with each other only. A value in a version that waits in a stage counts.

You can tick the box on a field that is in use. If no item has a value in it, the field is
unique at once. Otherwise the rest of what you changed is saved, and the site checks the
values in the background, a thousand items at a time, each time cron runs. The field's
page says so, and says when the check still waits for cron to begin. It shows how many
items are checked; "Show how far it is now" loads it again. Until the check is done the
field is not unique. A save is already refused when it changes the field to a value that
another item is known to have; an item whose value you leave alone always saves.

Turning the box on, "Check again" and "Cancel the check" need a moment in which no item
of the type is being saved. During a long import they change nothing and say so: try
again when it is done.

When no two items have the same value, the field becomes unique by itself. Otherwise the
page lists the values that several items have, at most the first 100, with a link to each
item. Change the values, then press "Check again". "Cancel the check" ends the check, or forgets the
list, and the field stays as it was. So does clearing the box while the check runs.
Deleting the field does too. Values and items you may not see are counted, not shown.

Changing "Ignore upper and lower case" on a field that is unique checks it again in the
same way, and the field is not unique until that is done.

A configuration file that turns `unique` on for a field in use starts the same check, and
`trovato config import` names the fields being checked. So does a plugin that declares it.
A file that does not ask for `unique` stops a check that runs, as clearing the box does. On the host
of a site that has not changed the type, where the check is for every site that has not, the
file is that site's own word: the site keeps its own copy of the type from then on, with
`unique` or without it as the file says, and the check goes on for the others.

On a site's own host, a type the site has not changed is checked by whoever runs the
network, and the page says so. They do that on the same page of the main site. Where the
main site has changed the type itself, the page shows the check for the other sites apart
from its own, with the same buttons. The tools `unique_check_again` and
`unique_check_cancel` take `other_sites` for it.

## Who sees a field of a profile

The fields of the content type Profile have a choice more, "Who sees this", on the
same form. Manage fields shows it for each field.

| Choice | Who sees the field | Stored as `visibility` |
|---|---|---|
| Everybody who may see the profile | whoever holds `access user profiles`, a visitor too when visitors hold it | `public` |
| People who are signed in | those of them who are signed in | `members` |
| Only the person and who administers accounts | the person, and holders of `administer users`, who see every field whatever is chosen | `private` |

A new field is the last until you choose another. What you close is gone at once, from
pages that were kept for visitors too. A listing that filters or sorts people by a field
leaves out, for a viewer who may not see that field, everybody but themselves. While a
plugin that decides field access is missing or fails, it leaves them out as well.

A link field that names an item of the site shows the link to who may open that item.
Listings cannot filter or sort people by such a link, include anything matched by it, offer
it as a choice, or show its text alone: there the field counts as empty, for administrators
too. A link to an address works as any value does.

Deleting a field keeps what people said in it, and shows it to nobody, administrators
included. It is in each person's own download. A new field of the same name shows it
again, to those you choose for that field.

The six fields about notifications offer no choice: how somebody is told of things is
always their own. People fill in their profile on their account page, `/user/profile`,
which says under each field who sees it, with "at most" where a limit of the field, or a
plugin that decides field access, may keep it from more. While such a plugin is
missing or fails, the fields are off that page and off everybody's profile until it is
repaired, and only administrators still see them; the rest of the page still saves. A
field cannot have a name that page has for the account: `name`, `mail`, `display_name`,
`timezone`, `data_retention_days` or `current_password`, nor `title`, `status`, `log`,
`op` or `fields`, nor one that starts with an underscore.

A profile is not moderated: its type has no such setting, because a person saves their own.

A required field asks for its value from who fills it in or already did: a person who
left it empty can still save the rest of that page.

Only a field that everybody who may see the profile sees can have the rule `unique` (no
two people with one value), and a public field with it tells anybody who edits a profile
that a value is taken; a field that has the rule cannot be closed, nor be limited to some
roles on the Field access tab, until the rule is gone. A plugin that decides field access
is not checked for this: one that hides a public field with the rule from somebody lets
that person find out by guessing, so do not give the rule to a field such a plugin
narrows.

### Pictures and files on a profile

A profile takes no new Media field, nor a field of sections with one in it: Manage fields
does not offer it, and a configuration file that adds one is refused. Who may open a file
follows from the site's content that shows it, and does not yet follow a profile. A field
a site has already stays, and says to the person who fills it in who sees it on the
profile and who can open the file: whoever added it, whoever manages media or files, and
others only where the site's content shows it.

Long text, sections, blocks and a page layout can still show a picture by its address, and
the field's sentence is about the text alone. Such a picture opens for whoever added it
and whoever manages media or files, even in a field that only the person sees. For
everybody else it is not found, even in a field everybody sees, unless content they may
see shows it as well.

## On a content type

Structure, Content types, Edit (`/admin/structure/types/{type}/edit`).

**Title rules**: whether the title is required, its shortest and longest
length (at most 255) and a pattern it matches. A pattern is kept exactly as
typed, a space at either end included. A title rule that stored titles break
is set all the same, and the type's form then says how many items have a
title it refuses; as with a field, those titles stay until an edit changes
them.

**Rules across fields**: each rule is a row.

- *At least one of these is filled in*: tick the fields (the title among
  them); an item must have at least one.
- *One field compared with another*: two fields of one kind (two numbers,
  two dates or two texts) and a comparison, such as "Opens is less than
  (before) Closes". The rule is skipped while either is empty.
- *A field required when a condition holds*: the field, and the field of the
  condition with "equals" a value (a list key, `1` for a checked box, nothing
  for an unchecked one) or "is filled in". "Published" in the condition is the
  item's status, `1` published and `0` not.

Choose a kind under "New rule" and press "Add rule" to add a row; press
"Remove this rule" on a row to remove it. Both show the form again with the
row added or gone and save nothing, so the editor works with the keyboard and
with no script; Save content type saves the rows. A row naming a field the type
does not have, two fields that cannot be compared, or a field a condition on
another field can hide is refused beside its control. A rule a plugin
declares on one of its fields is judged too and only the plugin changes it;
a rule the rows cannot show (one with several conditions) is kept as written
and can be removed. The form holds at most 100 rules; a type given more (by a
config file) is shown but saved only from its config file, so no rule is cut
off.

On a site's own host the site's owner (`administer site item types`) has the
same forms for every content type the site has. A change to one that came with
the system or a plugin is the site's alone, and **Put back as shipped** on its edit
page undoes it.

## A plugin's types

A content type or field a plugin declares is edited like any other, and the
edit survives a restart and a plugin update. At every boot the kernel merges
the plugin's declaration setting by setting: a setting nobody changed takes
the plugin's new value, and a setting an administrator changed stays, on each site
that changed the type. How much of a
field is translated never changes this way on a field the type has, because a
translation may hold a value that would not show any more. The
first boot after the upgrade that brought this keeps every setting that
differs from the plugin's and logs each once. A field the plugin no longer
declares stays on the type with its values, and Plugins lists it under
"Fields a plugin no longer declares"; delete it from the type's fields when it
is no longer wanted.

## Config import

`trovato config import --dry-run` lists what an import would change in each
content type, and an import never removes a field that items hold values in;
see the [command line reference](../cli-reference.md#trovato-config-import---dry-run).
