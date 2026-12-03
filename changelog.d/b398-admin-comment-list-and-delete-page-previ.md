The comment admin pages show a comment's text with its real punctuation. The
moderation list (`/admin/content/comments`) names a comment with no subject by
the start of its body and previews the body, and the delete confirmation names
it the same way; all three printed `comment.body | striptags | truncate(...)`.
Tera's `striptags` removes tags but keeps character references, and autoescape
then escapes their `&`, so a body holding `Tom &amp; Jerry&#8217;s` read
`Tom &amp; Jerry&#8217;s` on screen. They use the kernel's `plain_text` filter
now (B123), which decodes the references before autoescape escapes the text
once, so the same body reads `Tom & Jerry’s`. Nothing about how comments are
stored or shown on the front end changed.

No stock template can use `striptags` again: a unit test in
`theme::engine` walks `templates/` and every plugin's `templates/` and fails on
the word, pointing at `plain_text`. `admin_comment_preview_test` pins both
pages.
