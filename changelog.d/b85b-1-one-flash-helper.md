Status messages ("Saved.", "Content has been deleted.") work one way
everywhere. A handler calls `routes::flash::set(session, level, message)`
before it redirects, and the next page rendered for that session shows the
message once in its `messages` block, a front-end page as well as an admin
one. Before this, the admin screens kept twenty-one session keys of their own,
each with its own code to read and clear it and its own `flash` context value,
and nothing outside the admin could set a message.

The messages are kept under one session key as `UiMessage`s with a level
(`status`, `warning` or `error`), and translated when they are shown, in the
language of the page showing them. An admin page draws them in the shell as
before. The default theme's `base.html` draws them with the error ones as an
alert, and gives each entry the `type` and `text` a theme's `messages` block
already read, plus `html` with the message's link.

Plugins get the same thing: `ApiResponse::messages`, with
`ApiResponse::with_message` and `StatusMessage::status`, `warning` and `error`.
A themed answer shows its messages on itself; an unthemed one (a JSON endpoint)
leaves them for the visitor's next page. The field is optional and defaults to
none, so a plugin built before it is unchanged. It ships in 0.106.0, which no
tag has yet, so no version was raised for it.
