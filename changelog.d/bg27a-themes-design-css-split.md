The stock stylesheets are split so a theme other than the stock one no longer
inherits the stock look, the first step of the six base themes designed in
`docs/design/themes.md`. `static/css/base.css` is now the one kernel component
sheet every theme links: comments, the pager, gather chrome and lists, form
inputs, the login card and the account pages, all read from custom properties
whose defaults are the old values, and it no longer removes the underline from
links. `static/css/theme.css` keeps only the stock theme's palette, fonts and
decoration, and `base.html` links it only when the stock theme renders, through
a new `theme_name()` template function. The public account templates and the
comment thread carry no inline `style=` any more: their values became classes,
scripts show and hide with the `hidden` attribute, and the comment indent is a
`comment--depth-N` class that stops at depth 6 (a deeper reply gets
`comment--deep`), and at depth 3 on screens narrower than 30rem so a deep reply
no longer scrolls a phone page sideways, indenting from the start edge so right to left threads indent
from the right. The stock theme otherwise looks the same; a test fails if an inline style
returns to those templates.
