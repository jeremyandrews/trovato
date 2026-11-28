Moving the admin forms onto the form pipeline left several gaps between what a
form showed or submitted and what the pipeline checked and told plugins. Each
gap is now closed where it starts.

- **Plugins heard nothing of inputs drawn outside a form's own elements.** A
  form's rendered input list was built only from its elements, and
  `posted_values` drops anything not on it. So the content list's row
  checkboxes, the permission grid, the pathauto regenerate buttons, and every
  submission confirmed on `/admin/confirm` (which carries the original fields
  back as markup) reached `tap_form_validate` and `tap_form_submit` with none
  of their values. A form now declares the inputs the page draws for it
  (`Form::associated_input`), and the confirmation page declares the
  original form's inputs. `name[]` values (row checkboxes, multiple selects)
  reach plugins as a list.
- **Adding a field with JavaScript on skipped the plugin taps.** The field
  screen's "Add field" posts to `/system/ajax`, which added the field without
  `tap_form_validate` or `tap_form_submit`, and loaded the form state without
  checking whose it was. It now recalls the state for the signed-in user, only
  for a field screen's form, and runs both taps, as the same form posted
  without the script does.
- **A plugin's refusal of a delete, clone or row action read "The form has
  expired".** The only errors that reach those forms are a plugin's or an
  expired form's, and every one-button form threw them away. They now go
  through `admin_form::refused`, which shows the plugin's words and keeps
  "expired" for an expired form.
- **Maintenance mode, the cron scheduler interval and "Run cron now" never
  told plugins they were saved.** They called `FormService::process` directly
  and skipped `tap_form_submit`. They now use `admin_form::check` and
  `submitted` like every other admin form.
- **A plugin could turn a GET form into a POST form that could never
  submit.** Whether a form gets a token and saved state was decided from its
  method before `tap_form_alter`, which could then change it. The method is
  now fixed, like the form's id and token.
- **The session's CSRF tokens ran out.** Each pipeline form mints its own
  single-use token, so a signed-in page view spends two or more, and an
  assistant conversation six, against a budget of 10. A form left open while
  a few pages were read in another tab was refused. The budget is now 32. The
  Log out forms, which `/user/logout` checks by token alone, no longer save a
  form state row on every signed-in page view.
- **An empty Filter press counted as a filter.** The filter button is named
  `op`, and a listing counted every parameter but `sort` and `page`, so an
  empty listing said "No content matches this filter." with a Clear filter
  link. `ListQuery` now ignores the button.
- **The installer forgot what was typed.** A refused admin or site step came
  back with its username, email, site name, slogan and site email emptied.
  They are now kept. Passwords are still never shown again.
- **A tile could be saved with no label.** Admin forms render `novalidate`, so
  the label's `required` was never enforced. It is now checked on the server.
- **Site data in admin selects was run through translation.** Category, tag,
  stage, content type and field names in admin selects were looked up in the
  catalog, so a German admin interface showed a category named "Page" under
  its translated name. Such selects now print their labels as they are
  (`FormElement::data_options`).
- **"Username '…' is already taken.", "Email '…' is already in use." and "A
  role named '…' already exists." were only ever shown in English.** The
  value was filled in before the catalog lookup, so the lookup never matched.
  These messages are now translated into the admin language first.
