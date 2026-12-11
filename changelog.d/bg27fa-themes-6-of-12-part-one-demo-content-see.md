Comment threads are nested lists, so screen readers announce reply depth;
`trovato generate --demo themes` seeds demo blogs.

The stock `elements/comments.html` now renders a thread as `<ol
class="comments__list">` with each reply in an `<ol class="comments__replies">`
inside its parent's `<li>`. Each comment has one heading, `h3` at the top
level and one level deeper per reply up to `h6`, holding the author, the time
and the subject (which is no longer a heading of its own), and its Reply link
is named "Reply to <author>". From depth 4 a comment carries "In reply to
<author>" (or, when the comment it answers is on an earlier page, says so),
which `base.css` shows below 30rem, where the indent now stops at depth 3,
and from depth 7 on wider screens. The thread context gains `in_reply_to`,
`in_reply_to_earlier_page`, `replies_follow` and `lists_closed` on each
comment; a site's own `elements/comments.html` keeps working unchanged.
The comment pages' `elements/comment-single.html` takes the heading level as
`shown_heading` (2 when a site's own `comment-page.html` sets none).

`trovato generate --demo themes` writes five demo blogs at `<name>.demo.test`
(a sailing log, a family journal, kernel news, photography and a magazine)
from `assets/demo/`, into an empty database only, for the theme screenshots
and accessibility checks. Its photos are CC0, each with its source in
`assets/demo/SOURCES.md`.
