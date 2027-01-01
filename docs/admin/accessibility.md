# Accessibility of the administration

The target is WCAG 2.2 AA on every admin page, by keyboard and by screen
reader, in light and dark, right to left, at 320 CSS pixels wide and at 400%
zoom. This page says how that is checked and what a screen reader user hears.

## What checks it

| Check | Where | Runs |
|---|---|---|
| Contrast of every text pair (4.5:1) and every boundary and the focus ring (3:1), computed from the token values in both themes | `crates/kernel/src/routes/admin_design_tests.rs` | `cargo test` |
| Logical properties only, in `admin.css` and in any inline style left in an admin template; focus ring at least 2px | same | `cargo test` |
| Every admin route listed once, in the group the registry gives it | same, against `docs/admin/inventory.md` | `cargo test` |
| Page anatomy: skip link first, one `main#main`, banner, `nav` "Administration", search landmark, one `h1` that leads the `<title>`, breadcrumb ending at the page with `aria-current`, no tablists | `crates/kernel/tests/admin_anatomy_test.rs` | `cargo test` |
| No untranslated interface text on any admin page | `crates/kernel/tests/admin_i18n_test.rs` (see [translation.md](translation.md)) | `cargo test` |
| axe-core, WCAG 2.0/2.1/2.2 A and AA, on every GET page in the inventory, in four modes: light, dark, 320 px, and the right-to-left pseudo locale; no sideways page scroll at 320 px; every admin icon (`svg.admin-icon`) hidden, not focusable, and never the only content of a link or button | `tests/admin-a11y/specs/axe.spec.mjs` | CI job "Admin accessibility" |
| Keyboard: skip link, sidebar disclosures by Enter and Space (and remembered), the current page's group never saved, the narrow-screen menu (Escape closes it and returns focus), search by Tab and Enter, a visible focus ring on everything focusable | `tests/admin-a11y/specs/keyboard.spec.mjs` | same |
| The accessibility tree of each page type, and of the open command palette | `tests/admin-a11y/specs/aria.spec.mjs` | same |
| The dashboard's panels (regions named by their headings, state in words), "Who can do this?" (last in `main`, answers for its page) and the accessibility report | `tests/admin-a11y/specs/dashboard.spec.mjs` | CI job "Admin accessibility" |
| The edit bar on a public item page (docs/design/themes.md, "The edit bar"): axe on the page with it, light and dark, Tab from the top of the page to Edit, and nothing of it in print or for a visitor | `tests/admin-a11y/specs/item-tasks.spec.mjs` | CI job "Admin accessibility" |
| The command palette: modal, combobox and grouped listbox, Up/Down/Enter/Escape, focus returned, `/` ignored in text fields, the live count, the same results as the page, axe on the open palette | `tests/admin-a11y/specs/palette.spec.mjs` (also run under WebKit, Safari's engine, by hand) | CI job "Admin accessibility" |
| The interactive spreads on the front end (docs/design/display.md, section 4): the carousel by keyboard, by touch at 390 px (a swipe wraps from the last slide to the first and back), with script refused, with reduced motion and with autoplay stopped by hover, focus and its button; the gallery's lightbox (focus kept inside and given back, keys, swipe, loop); the accordion; tabs and their narrow screen accordion; axe on each. Light mode only, over the photo stories `scripts/seed-stories.sh` writes | `tests/admin-a11y/specs/spreads.spec.mjs` | CI job "Admin accessibility" |

Running the browser checks locally, against a site started with
`TROVATO_PSEUDO_LOCALES=1` and seeded with `scripts/seed-site.sh` (which runs
`trovato generate`, then `scripts/seed-stories.sh`):

```sh
cd tests/admin-a11y
npm ci && npx playwright install chromium
export ADMIN_A11Y_BASE=http://localhost:3000 ADMIN_A11Y_USER=gen_admin ADMIN_A11Y_PASSWORD=…
npm test                                              # all four modes
npx playwright test --project=narrow specs/axe.spec.mjs   # one mode, every page
npm run screenshots                                   # docs/images/b199/
ADMIN_A11Y_RECORD_ARIA=1 npx playwright test --project=light specs/aria.spec.mjs   # screen-reader/
```

A pull request that changes no stylesheet, none of these checks and nothing they
run on is checked in two of the modes, `light` and `rtl` ([In CI](#in-ci)), so before pushing a change to
an admin page, run the one it could break: `--project=narrow` for a table, a form
or anything wide, `--project=dark` for a color.

A parameterised route (an edit page) is opened at an address found by
following links from its listing. Only the routes in `EXPECTED_UNSEEDED`
(`tests/admin-a11y/routes.mjs`) may go unopened, each with the reason the
generated site has nothing to open; any other route with no address fails, so a
listing that stops linking to its pages fails the job rather than dropping
them. A plugin page may answer 404 only when the plugin is not one the site
installs (`scripts/seed-plugins.txt`, read by both the seed script and the
checks).

### In CI

A pull request skips these checks when every file it changes is on a list of
paths proven unable to affect them: tests, changelog fragments, `deploy/`,
`verification/`, and `docs/` but for `docs/admin/`, whose inventory names the pages
to open. Any other that changes a stylesheet, or a file these checks run on, is
checked in all four modes, and so is every push to `main`, every dispatched run and the
nightly run. Every other pull request is checked in `light` and `rtl`, on
every page, and leaves `dark` and `narrow` to `main`
([testing-ci.md](../testing-ci.md#what-a-pull-request-may-skip) has the rule, the
list and the evidence for both).

The checks run in two parts, for two modes as for four, each a CI job with its
own database, Redis, seeded site and server, because the right to left mode
changes the administrator's language: two workers on one site would change it
under each other. `a11y-kernel` in `ci.yml` builds the kernel and the plugins
once, for these parts and for the Theme accessibility job's; `admin-a11y-modes`
says which modes, and in how many parts (`scripts/ci-admin-a11y-modes.sh`). A
part refuses a kernel built from another commit.

`tests/admin-a11y/scripts/parts.mjs` deals the tests out, with the Theme
accessibility job's code ([themes.md](../design/themes.md), "The parts of a
theme's checks"). It asks Playwright for the full list and keeps a spec file
in one mode whole, so `axe.spec.mjs`, half of the time, is one piece a mode. Each
piece, dearest first, goes to the part with the least so far, by the times in
`scripts/costs.json`. Those times only balance the parts: a spec file missing
from them still runs.

The last job, `Admin accessibility`, is the one result to look for. It fails
unless every part passed and the parts' own reports hold every test of the
full list of the modes this run was to check exactly once, and it is red when
the run is cancelled. When the checks were skipped as above it passes only if the
kernel was built and no part ran, and its summary says so. Otherwise its summary names the modes to check and those left to
`main`, and says that they were checked only when they were. Each part keeps its report for seven days as `admin-a11y-report-<part>`,
and one that fails or is cut off keeps its traces and server log as
`admin-a11y-failures-<part>`.

A part's limit of 40 minutes is there to catch a hang. When the slowest part
nears 20 minutes, raise its number of parts in `scripts/ci-admin-a11y-modes.sh`
by one; only the cases of `scripts/ci-scripts-test.sh` that name the number change
with it. To run one part locally: `node scripts/parts.mjs run 1/2`, with the
variables above, and `MODES='["light","rtl"]'` for those modes alone.

## What a screen reader user hears

From the accessibility trees in [screen-reader/](screen-reader/), recorded by
`aria.spec.mjs` from Chromium's tree. These are the trees VoiceOver and NVDA
read from; no live VoiceOver session was recorded for this part (see "Not
done" below).

**Every page** starts with "Skip to main content, link". Next comes the banner: the
Trovato link to the Dashboard, then a search landmark holding "Search the
administration, search field" and a "Search" button, then "View site" and
"Your preferences". Next is the "Administration" navigation: the Dashboard
link, then seven level-2 headings, each holding a button named for its group
("Content, collapsed" or "expanded"). Only the group holding the current page
is expanded, so only its links follow its heading: Overview, then its pages,
the current one announced as "current page". Every other group is a
collapsed button, and on the Dashboard all seven are. A group's icon is
silent: the button's name is the group's name alone. Tree of a page three
levels down (Edit role): [screen-reader/deep-page.yml](screen-reader/deep-page.yml).
Main follows. On every page except the Dashboard it starts with the
"Breadcrumb" navigation, for example "Administration, link; Content, link;
Content", where the last item is the current page and not a link. Then comes
the page's one level-1 heading and its intro sentence.

- **Dashboard**: "Dashboard, heading level 1", the intro, then the panels,
  each a region named by its level-2 heading: "Your recent content", "Waiting
  for you", "Scheduled tasks", "Recent errors". Each starts with a sentence
  that gives the state and its numbers in words ("7 things wait for you.",
  "4 errors in the last 24 hours"), then a list of links; the comments row is
  the link "7 comments waiting for moderation". Then "Areas you may use,
  heading level 2". Each group is a region named for it, holding a level-3
  heading that is a link to the group's landing page ("Content, link"), then
  its status lines as sentences ("4 unpublished items", "0 blocked
  accounts"), then its main action as a link ("Add content", "Add content
  type", "Add user"). A count a panel gives is not repeated on a card, so no
  number is heard twice, and the Dashboard says nothing about cron outside
  the Scheduled tasks panel. The icon chips are silent. A "Create" region
  lists one link per content type. "You" says "Signed in as gen_admin" and
  offers Your preferences and a Log out button. Tree:
  [screen-reader/dashboard.yml](screen-reader/dashboard.yml).
- **Group landing page** (Content, Structure, Reports, People): "Content,
  heading level 1", what the group is for, the main action as a link ("Add
  content"; Reports has none), then a list of tiles. Each tile is a level-2
  heading that is a link to its page ("Comments, heading level 2, link"), the
  page's one sentence, and, where the page has one, its state as a sentence
  ("7 comments waiting for moderation", "4 unpublished items", "4 errors in
  the last 24 hours", "No run in the last 24 hours"). Waiting work is drawn
  as a badge, but the badge is the same paragraph: it is heard once, as the
  sentence, and its words say that something waits. Only pages the listener
  may open are there, and a count is only there for whoever may open all it
  counts. Trees:
  [landing-content.yml](screen-reader/landing-content.yml),
  [landing-structure.yml](screen-reader/landing-structure.yml),
  [landing-reports.yml](screen-reader/landing-reports.yml),
  [landing.yml](screen-reader/landing.yml) (People).
- **List** (Content; the pattern is [design.md section 9](design.md#9-table-pattern)):
  the heading, the intro, "Moderated content" and "Add content" links, then
  a search landmark named "Filter content". It holds a "Title contains"
  search field, "Type" and "Status" comboboxes and a "Filter" button. Next
  comes the count, for example "12 results". After a filter or sort the same
  words are announced as a status. The bulk action follows: "Bulk action"
  and "Target stage" comboboxes, an "Apply" button and a status that counts
  the selection ("Selected: 3"). The table is a scrollable region named
  "Content items", announced with its caption. Its first column header is a
  "Select all items" checkbox, announced "mixed" when only some rows are
  checked; every row checkbox is named for its item. Sortable column
  headers hold a button ("Title, button"), and the sorted one is announced
  "sorted ascending" or "descending". Each row starts with the item's title
  as a row header. Its state is a word ("Published"), the same in every
  row; nothing about it is spoken differently. Its date is the viewer's
  own time, said as written ("31 Dec 2025, 23:59", "Today, 14:05"). Each
  action shows only its verb, and is heard as the verb then the row's
  name: "Edit Post 3, link", "Revisions Post 3, link", "Delete Post 3,
  link" (Delete opens a page that asks first). A screen reader's list of links therefore names every item,
  and a voice-control user says the visible word ("click Edit") and is
  offered one per row. The row itself is read as its cells in order,
  ending with "Edit Revisions Delete". Last comes the "Pages of content"
  navigation, where the current page is "current page".

  Every listing row follows the same shape (design.md section 9): a row
  header holding the row's name, the state as one word, dates in the
  viewer's timezone, and actions named "verb, row". In Files an image row
  starts with a thumbnail, which is silent (`alt=""`); the file's name
  follows it.
- **Confirmation** (after Delete, with or without JavaScript): "Delete Post
  3, heading level 1", a sentence saying to check what will happen, then the
  question, "Delete Post 3? This cannot be undone.". It is followed by a
  "Delete Post 3" button and a "Cancel" link back to the listing. A bulk
  delete says how many: "Delete 2 selected items? This cannot be undone.".
- **Form** (Add stage): the heading, the intro, then each field by its
  label with "(required)" spoken as part of the name ("Machine name
  (required), edit text"). The hint is read as the field's description. The
  checkbox is "Default stage for new content", with its explanation as the
  description. "Create stage" is a button and "Cancel" a link.
- **Form with errors** (Add role, saved empty; the form pattern is
  [design.md section 8](design.md#8-form-pattern)): the page title starts
  "Error:". Focus is on an alert, "There is a problem", which is read at once
  and lists each problem as a link ("Role name is required."). Following a
  link moves focus to the field, which is announced as invalid, with the
  problem as its description ("Error: Role name is required."), after its
  hint.
- **Form built in Rust** (Add content, Add stage): read exactly like a
  hand-written form. Every field comes from the same macros, so a listener
  cannot tell the two kinds apart. Radio and checkbox groups are groups named
  by their legend. Collapsed settings are a "disclosure triangle" button
  (`summary`), opened with Enter or Space.
- **Settings form** (Site settings): the fieldsets are groups named by their
  legends. Just before Save, a paragraph starts "What this changes:".
- **Media picker** (a file field's "Browse media"): a modal dialog named
  "Choose media". Its controls are a labelled Type combobox, a "Search files"
  search field and a "Choose files to upload" file chooser. Each file is a
  toggle button named by its file name, pressed when chosen. After each
  search the number of files shown is announced as a status. Escape closes
  the dialog and focus returns to "Browse media".
- **Your preferences**: a group "Colour theme" with three radio buttons,
  System, Light and Dark, and the hint as their description. Next is the
  "Administration language" combobox, where each language is named in its own
  language and marked with its language code. A "Search shortcuts" group
  holds the checkbox "Open search with /" and the combobox "Another key to
  open search", each with a hint. A sentence says what the
  change affects, and a "Save preferences" button follows. A separate "Sign
  out" section holds the Log out button. After a save the page says "Done:
  Your preferences were saved." as a status message, which is announced
  without moving focus.
- **Search results**: "Search results for “content”, heading level 1", a
  second "Search again" search landmark with the query filled in, then
  "N results" as a status message. Then one region per kind, named by its
  level 2 heading (Pages, Settings, Content, People, Plugins, Log
  messages). Each lists its results as links, each followed by where it
  lives or what it is ("Setting on Site settings", "page, published",
  "Plugin, enabled"). A kind with more matches ends with a link such as
  "All matches in Content".
- **Who can do this?** (the link at the foot of each page, for someone who
  may change permissions): "Who can open Menus, heading level 1", then the
  region "What it needs" ("Menus needs the permission “administer site”."),
  then "Roles that may open it", a table captioned "Roles that may open
  Menus" with one row per role, headed by the role's name as a link. Tree:
  [screen-reader/who-can.yml](screen-reader/who-can.yml).
- **Accessibility report** (Reports): three regions, "Images without a text
  alternative" (a sentence with the number, then a captioned table whose
  row headers are links such as "Add a text alternative to photo.jpg"),
  "Your settings" and "How this administration is checked". Tree:
  [screen-reader/a11y-report.yml](screen-reader/a11y-report.yml).
- **Cron** (Reports): regions "Last run", "Run now", "Built-in scheduler" and
  "Resident queue runner", each a level-2 heading with its state in a
  sentence first ("On: this server's runner drains queued jobs every 3
  seconds..."), then its form: "Run the resident queue runner, checkbox,
  checked" and "Queue runner cycle (seconds) (required), edit text". Tree:
  [screen-reader/cron-report.yml](screen-reader/cron-report.yml).
- **Search settings** (Configuration): the settings form's fieldsets, then a
  second region, "Embedding", holding the group "Embed when saved": its
  explanation, then one checkbox per content type named "Basic Page (page)"
  and so on, announced checked or not, and the "Save embedding setting"
  button. Tree:
  [screen-reader/search-settings.yml](screen-reader/search-settings.yml).
- **Command palette** (Quick search, `/`): a modal dialog "Quick search"
  holding a search landmark: "Quick search, heading level 2", then
  "Search the administration, combobox, collapsed" and the instruction
  "Up and Down move through the results, Enter opens one, Escape closes."
  as its description. After typing, the combobox is expanded, and
  "18 results" is announced politely. The listbox "Results" holds a group
  per kind, named "Pages", "Settings" and so on. Down makes an option active:
  the tree gives its name, for example "Content Administration › Content",
  and its selected state. Focus stays in the combobox throughout. Tree:
  [screen-reader/palette.yml](screen-reader/palette.yml).

Messages say what they are in words as well as colour: "Done:", "Warning:"
and "Error:". Errors are alerts, read as soon as they appear; the rest are
status messages.

## Keyboard

Nothing opens on hover. Tab order follows reading order: skip link, banner
(search, account links), sidebar, then the page. A sidebar group's button
toggles with Enter or Space. Only the group holding the current page starts
open; a group opened (or closed again) by hand is remembered for the next
page. Closing the current page's own group is not remembered: it is open
again on the next page in it. A focused sidebar link or group button shows
the hover surface as well as the focus ring. Below 48rem the sidebar
sits behind a "Menu" button. Opening it does not move focus, so the sidebar
is the next stop after the banner. Escape closes it and returns focus to
the button. Every focusable element shows a 3px ring 2px outside it, in
the focus colour, and in system colours under forced colours.

On a form, the fields come in reading order and Save follows them. The
"Cancel" link comes after Save. On a form taller than the window, the Save
bar stays at the bottom of the screen, and the page scrolls a focused field
clear of it. Leaving a form with unsaved changes asks first (the browser's
own question), and only then.

Search: in the banner, type and press Enter for the results page, which
works without JavaScript. With JavaScript, "Quick search" opens the command
palette. So does `/` while focus is not in a text field, unless you turn it
off in Your preferences ("Open search with /"). There you can also add
Control+K (Command+K on a Mac) or Alt+K (Option+K), which work in text fields
too. In the palette, type to search. Down and Up move through the results
and wrap at the ends. Enter opens the active result, or the full results
page when none is active. Escape or Close shuts it, and focus returns to
where it was.

On every page, for someone who may change permissions, the last stop in
the page content is "Who can do this?". Enter opens the answer for that page.

On a listing, Tab reaches the filter fields, then the column headers' sort
buttons (Enter sorts), then each row's checkbox and actions. Space checks a
box; checking "Select all items" checks every row. Delete leads to a page
whose button does it and whose "Cancel" link goes back. Nothing deletes
without that second press.

## Not done yet

- **No live VoiceOver session.** No recorded VoiceOver or Guidepup session:
  driving VoiceOver needs the macOS accessibility permissions granted
  interactively, which an unattended run cannot do. The trees above are what
  VoiceOver reads, but its exact wording and verbosity were not heard. For
  the command palette this matters most: `aria-activedescendant` is checked
  in Chromium and in WebKit (Safari's engine), but not yet heard through
  VoiceOver in Safari. If VoiceOver does not follow it, the fallback in
  [design.md section 10](design.md#10-search-pattern) applies.
  The B245 pass (wayfinding: the sidebar, landing tiles, status lines and
  badges) was again written from the recorded trees: on the Mac Studio,
  turning on VoiceOver's AppleScript control and retrying still left every
  VoiceOver command waiting on an Automation permission that only a person
  at the machine can grant. The B246 pass (listing rows, their actions,
  states and dates) was written from the trees for the same reason: with
  VoiceOver's AppleScript control turned on, `osascript` still waited on
  that permission until it timed out.
- **Pages never opened.** The parameterised pages with nothing seeded to open
  (an access rule, a tile, a menu link, a record, an AI provider, a
  translation, a deletable text format) were not opened by the browser checks.
  The marker-mode and anatomy tests open what the test fixtures create.
