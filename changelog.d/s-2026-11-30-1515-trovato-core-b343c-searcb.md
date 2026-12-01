A `custom_html` tile's body is sanitized by its text format, and every
format's allowlist stripped a `<form>`, so a tile whose body was a plain
search form (such as one carried over from a migrated site's search block)
rendered with no form at all. `full_html` now keeps a simple GET search form:
a labelled text input, a submit button, and a handful of other form elements,
each with a narrow attribute list. A form's `action` survives when it is a
path on the site or an absolute URL on the site's own origin (`SITE_URL`),
which is written out as the path it names. A form whose method is anything
but GET is kept but made inert (`method="dialog"`), so a pasted login or
sign-up form submits nothing instead of sending its fields in a URL. Any
other or scripted `action`, an event handler, or an input of a type other
than text, search, submit, checkbox or radio, still loses that part, and
every other format still strips the whole form.

A new built-in "Search form" tile lets a site put a search box in a region
without writing any HTML: a label and a placeholder are its only settings
("Search" and "Search…" when blank or only spaces), and it renders the
kernel's own search form, in the viewer's language.

Each Search form tile gives its form, search box and button ids of its own, so two
on one page, or one on the page-not-found page beside that page's own search
form, never share an id, and each label focuses its own box.
