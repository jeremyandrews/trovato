A site theme that overrides `elements/comments.html` the way sites did before
the comment form moved onto the form pipeline shows its thread and a working
form to signed in members again, and a comment template that fails to render
says so instead of silently dropping the thread.

The pipeline change took `csrf_token` out of the thread context, so a site
template printing it failed to render for every viewer allowed to post, and
the kernel drew the thread as an empty string with a `warn` line. Anonymous
readers, whose branch never printed the token, still saw the comments, which
made the break easy to miss. The submit route had also stopped accepting the
token in `_csrf`. Both are back as deprecated aliases until 0.107.0:
`csrf_token` is the comment form's own `_token`, not a second token, and
`_csrf` is accepted on the comment submit route only, when there is no
`_token`, checked by the same single use, session bound verification.

A thread template that fails now logs an `error` naming the template and
Tera's message, once per template per process, and a viewer holding
`administer site` sees a short notice in the thread's place. The variables
the thread is given are documented in the theming tutorial and pinned by a
test that renders a template printing every one of them.
