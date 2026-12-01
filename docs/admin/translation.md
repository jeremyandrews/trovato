# Translating the interface

Every word the administration and the front end show goes through one function, `t`. It is
registered on every theme engine, whether or not the `trovato_locale` plugin
is enabled, so a template can use it unconditionally: with no translation, or
no locale service, it returns the English source with its placeholders
filled. The code is `crates/kernel/src/i18n.rs`.

## In a template

```text
{{ t(s="Save configuration") }}
{{ t(s="Delete the {label} stage?", label=stage.label) }}
{{ t(s="{count} item", plural="{count} items", count=total) }}
{{ t(s="Default", ctx="text format") }}
```

- **Whole sentences.** One string per sentence, with named placeholders.
  Never join translated fragments (`t(s="Edit") ~ " " ~ name`): word order
  differs between languages.
- **Placeholders** are `{name}`, filled from the call's other named
  arguments. Their values are data and are never translated. An unknown
  placeholder is left as written.
- **Plurals** take `plural` and `count`. The source has English's two forms;
  a translation has one form per CLDR plural category of its language (one,
  two, few, many, other; `i18n::plural_category` holds the integer rules for
  the languages Trovato ships and those like them). `count` is also the
  `{count}` placeholder.
- **Context** (`ctx`) tells apart the same English word used for different
  things, as gettext's `msgctxt` does. Use it only where a word really is
  ambiguous.
- **No markup inside a sentence.** A link goes after its sentence, as its own
  whole link text ("… <a>Edit the text formats</a>"); emphasis is dropped or
  becomes its own sentence. A code word is a placeholder value.
- **Data is printed as is**: titles, names, machine names, paths and numbers
  are values, not interface text. A fixed English label that comes from Rust
  (a status word) may be passed through `t(s=row.status)`.
- **Dates go through `admin_time`.** A date is not printed as a value: its
  words depend on the viewer. `admin_time(ts=…)` writes a `time` element in
  the viewer's timezone and the page's language ("Today, {time}",
  "Yesterday, {time}", "{day} {month} {year}, {time}", each translated, and
  the short month names with `ctx="short month"`); `admin_time_text(ts=…)`
  gives the same words as a string, to pass into a `t` argument. Rust passes
  the timestamp, never a formatted date: a `UiMessage` takes it with
  `.time("when", ts)`, and the message writes it in the language and
  timezone of the page that shows it. Never format a date with Tera's
  `date` filter on an admin page.
- `t` returns a string and is escaped like any value; never pipe it to
  `safe`.

## Messages built in Rust

A flash message, shown on the page after a redirect, is built in a handler
but must be translated when it is shown, in the language of the page that
shows it. Store an `i18n::UiMessage` in the session instead of a sentence:

```rust
UiMessage::new("{type} {title} has been created.")
    .arg("type", label)
    .arg("title", title)
    .link(format!("/admin/content/{id}/edit"), "Edit {title}");

UiMessage::new("{count} item published.").plural("{count} items published.", n);
```

The same message serves anywhere a handler hands words to a template: the
dashboard's panels and admin search results carry `UiMessage`s for their
sentences, and data (a title, a log message) goes in as an argument, so it is
escaped and never translated. A count always goes through `.plural(…)`, so
"1 error" and "3 errors" are each right in every language.

The admin shell renders it with `{{ t_message(m=flash) }}`, which translates,
escapes, and adds the link only when it is a path on this site. A plain string
in the same session key still works.

Other words a handler writes into HTML (a button in a form built in Rust) use
`routes::admin_nav::AdminText`: `AdminText::for_page(state, viewer, path)`
gives the viewer's admin language on an `/admin` page and the request's active
language anywhere else, `text.html("Preview", &[])` the escaped, translated string, and
`text.scope(|| render)` runs a form render so the form templates' own `t`
calls translate too.

## The admin language

The viewer chooses it under Your preferences (`/admin/preferences`); without
a choice it is the site's default language. It sets `lang` and `dir` on
`<html>`: `dir="rtl"` for a right-to-left language, so the layout mirrors
(the stylesheet uses logical properties only; a test enforces it).

The language is held for the length of a render by `i18n::scope`, because a
Tera function cannot see the template's context.

## The front end's language

A front-end page translates into the request's active language: the one
language negotiation chose (`middleware::language`: the visitor's choice in
the language switcher, the `/it/...` prefix, the browser's
`Accept-Language`, else the site default). Every request runs inside
`i18n::scope_request` (`middleware::scope_theme`), negotiation records the
language there, and every render the request makes reads it: the page, its
forms, the error page, a flash message (`t_message`), and `format_date`,
which writes the date the language's way. The admin shell's `i18n::scope`
wins over it for an admin render. `<html lang>` says the same language.

A string with no translation in that language is shown in the site's
default language, if that has one, and otherwise as its English source.

## Adding a translation

Translations live in the locale service (`trovato_locale`, enabled by
default), one row per string in `locale_string`. A site adds them from a
gettext `.po` file, the format every translation tool writes:

```sh
trovato locale import --language it it.po
```

Each `msgid` is the English source exactly as the template or Rust code
writes it, placeholders included; `msgctxt` is the `ctx`. Entries marked
`#, fuzzy` and entries with an empty `msgstr` are skipped. Running servers
read the new strings on the next request. `config export` writes the rows
as YAML with the rest of the site's configuration (`locale_string.*.yml`),
so they travel with it.

Start from the template of every interface string in the tree,
`translations/trovato.pot`: copy it to `it.po`, fill in the `msgstr`s (any
gettext editor reads it), and import that. Regenerate the template after
changing strings:

```sh
scripts/extract-pot.pl > translations/trovato.pot
```

It reads every `t(s="…")` in the templates (with its `plural` and `ctx`) and
the strings Rust hands to translation (`UiMessage::new`, a form builder's
`.title`, `.description`, `.placeholder` and `FormElement::submit`,
`i18n::text`, `i18n::html`). A `t(s=variable)` is found where the variable's
English is written, in Rust.

## Words built in Rust on the front end

A handler that writes interface words outside a template uses
`i18n::text(source, args)` (a page title it hands `render_page`) or
`i18n::html(source, args)` (escaped, for HTML it builds: a form's markup
element, a Cancel link after a button), both in the request's language. A
local link in such HTML starts with `i18n::request_language_prefix()`; a
template writes `{{ language_prefix }}` (`/it` on an Italian page, nothing in
the default language) before a local path, so the account links and the
like keep the visitor in their language.

Plural forms are stored under the singular
and plural joined by the ASCII unit separator, U+001F
(`i18n::plural_source_key`), and its translation is the language's forms joined
the same way, one per CLDR category in the order zero, one, two, few, many,
other. Not the NUL a compiled gettext catalogue uses: PostgreSQL text cannot
hold one. A `.po` file's `msgstr[0]`, `msgstr[1]`, ... are read in that order;
for a language whose file has fewer forms than its CLDR categories (Italian,
Spanish, French: "one" and "other" in gettext, one, many and other in CLDR)
the last form serves the rest.

## Pseudo locales

With `TROVATO_PSEUDO_LOCALES=1` two extra languages appear under Your
preferences. They need no translation files:

- **en-XA**, accented: every letter accented and each string about 30%
  longer, in brackets. Clipped text, a string that never went through `t`
  (it stays plain), and a layout that cannot take longer words show at once.
- **ar-XB**, right to left: the same text, wrapped in right-to-left marks,
  with `dir="rtl"`. The whole layout must mirror.

The browser checks (`tests/admin-a11y`) run every admin page in ar-XB.

## Marker mode: the untranslated-string test

With `TROVATO_I18N_MARKERS=1` (tests only) every string `t` returns is wrapped
in one pair of private use characters, and every value a template prints in
another. Letters left outside both on a rendered page reached it without
passing through `t`.

`crates/kernel/tests/admin_i18n_test.rs` turns marker mode on, starts at the
Dashboard and the seven landing pages, follows every admin link (one page per
route in `docs/admin/inventory.md`), and fails naming the page and the text
for any text node, `aria-label`, `title`, `placeholder`, `alt` or button value
that is untranslated. It reached 74 page types on the test fixtures.

`crates/kernel/tests/interface_text_guard_test.rs` is the same check done
statically on the source of every template (mail templates excepted) and
every script, and needs no database, so it is quick while editing:

```sh
cargo test -p trovato-kernel --test interface_text_guard_test
```

A template fails it with a letter in a text node or a shown attribute outside
a Tera tag (a brand name such as Trovato is allowed: `ALLOWED_WORDS`). A
script fails it when it assigns a literal word to `textContent`,
`innerHTML`, `innerText`, `placeholder` or `title`, sets one as an
`aria-label`, `title` or `placeholder`, or makes a text node of one; and when
it asks for a word the translated table below does not hold.

## Words a form builder writes in Rust

A form built in Rust carries English words as data: a field's title and
description, a button's text, a select's or radio's option labels. On an
admin form (an `/admin` action) the admin form templates
(`templates/admin/form/*.html`) pass each one through `t`, so they translate
like any template word and can be added to a `.po` file by their English
source.

The front end's form templates (`templates/form/*.html`) do the same since
B86b, so a front-end form (login, registration, a comment, the search box)
translates its builder words too. A widget's or a multi-value container's
title is the content type's field label, the site's data, and is printed as
it is.

Marker mode sees them too. While it is on, the theme engine prefixes each
such word with a third marker, `i18n::MARK_BUILT`. `t` drops that marker
before it looks the word up, so a word printed without `t` keeps it, and the
untranslated-string test reports it
(`admin_i18n_test::form_builder_words_are_translated_on_admin_forms_and_caught_where_not`).

## Words scripts show

Words a script fetches from the server arrive already translated. The
command palette's results (`GET /admin/search/suggest`) are rendered with
`UiMessage::text` in the viewer's admin language, markers stripped, so the
script only places them.

A script must not build English sentences. Every page (the admin shell
and the front end's `base.html`) renders one table of the words scripts use,
translated, `templates/script-text.html`:

```html
<template id="script-text" data-trovato-text><span data-s="Close">Chiudi</span>…</template>
```

A script asks for a word by its English source with `window.trovatoText`
(`static/js/trovato.js`, loaded in every page's head), with `{name}`
placeholders filled from an object:

```js
var tr = window.trovatoText;             // trovato.js
tr('Close');                             // "Fermer"
tr('Selected: {name}', { name: file });  // a whole sentence
```

A source missing from the table comes back as is. To add a word, add a line
to `templates/script-text.html` and use the same source in the script; the
guard test fails for a script word the table lacks. The page builder editor
is TypeScript bundled by esbuild (`plugins/trovato_page_builder/editor`): its
words go through `tr` (`src/i18n.ts`), the same function, and the guard reads
its sources. The Puck library's own interface words are not reached.
