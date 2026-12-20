Category: Removed

The comment thread's `csrf_token` and the comment submit route's `_csrf` field, deprecated in 0.106.0, are gone; a site's own `elements/comments.html` prints `{{ comment_form | safe }}`.
