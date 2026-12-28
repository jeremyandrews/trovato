A site builder now sets every field rule in the admin, without code. The field
form offers the constraints the field's type can hold (shortest and longest
value, smallest and largest value or earliest and latest date, a pattern, a list
of allowed values), and the content type form gains the title's rules and an
editor of rules across fields ("at least one of", a comparison of two fields,
a field required when a condition holds), whose rows are added and removed by
submitting the form, so it works with no script. Each is checked by the same
code that judges every write, and a refusal is shown beside the control it is
about with what was typed kept. A constraint that items already stored break
is set all the same, with a message giving how many: those items keep their
values and still save while the value is left alone.

An administrator's change to a plugin's type or field now survives a restart.
The registry used to put a plugin's own field settings, and the type's label
and description, back at every boot. It now keeps, beside each field, the
plugin's last declaration of it in `settings.declared`, and compares setting by
setting: one still equal to what the plugin declared takes the plugin's new
value, one an administrator changed stays. The first boot after this release
has no record yet, so every setting that differs from the plugin's is kept and
logged once. A field a plugin stops declaring stays on the type, and the
plugins page lists it. The record never reaches a form, the JSON API or an
exported file.

`trovato config import --dry-run` now lists, per item type, each setting it
would replace (`has_title` and the kind among them), a new order of its
fields, each field it would add or remove and each field setting it would
change, and a config import that would remove a field holding values (in a
live item, an open stage revision or a translation; an empty value does not
count) stops before writing anything, naming the type, the field and how
many items hold it. The type's own write counts again with its items locked.
