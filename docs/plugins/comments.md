# Comments

The `trovato_comments` plugin lets people comment on items, reply to each other
in threads, and edit or delete their own comments. Moderators get a list of
every comment where they can approve, unpublish, mark as spam, edit or delete
it. The comment code itself is in the kernel; this plugin switches it on and
declares its permissions.

A comment is an item of the type `comment`: its subject is the title, its text
is the field `body`, and it names the item it is on. It has a revision for each
change, plugins read and save it through `item-api`, and what a comment must
have is the type's rules: a subject or a body, and a subject of at most 255
characters. No listing, search result or feed shows a comment as a page of its
own. The name `comment` in SQL is a view with the columns the table had; it can
be read, by a gather or a plugin that declares it, and refuses every write.

**On by default:** yes. The default applies only when a site first discovers
the plugin; turn it on or off at **Plugins** (`/admin/plugins`) or with
`trovato plugin enable trovato_comments` / `trovato plugin disable trovato_comments`.
While it is off, every comment address below answers "Page not found".

## Configuring it

- **Content, Comments** (`/admin/content/comments`): every comment, with its
  author, its item, its status and when it was posted. Each row offers
  **Approve**, **Unpublish**, **Spam**, edit and delete.
- **Comment settings**, below that list (it posts to
  `/admin/content/comments/settings`):
  - **New comments**: **Publish immediately** or **Hold for review**. This is
    the `comment_default_status` site setting. With nothing set, comments are
    published at once. With **Hold for review**, a new comment waits as
    "Pending review" unless its author holds `skip comment approval` or already
    has three approved comments. That threshold has no field on this screen.
  - **E-mail content authors about new comments**: when ticked (the default),
    an item's author is e-mailed when a comment on it is published or approved.
- **Per content type**: edit a type at **Structure, Content types**
  (`/admin/structure/types/<type>/edit`) and find **Comment settings**:
  open, closed or hidden; threaded or flat; oldest or newest first; comments
  per page.
- **Per item**: someone with `set item comment status` can open, close or hide
  comments on one item, overriding its type.

Visitors use `/comment/reply/<item id>`, `/comment/<id>/edit` and
`/comment/<id>/delete`; `/comment/<id>` is a comment's permalink.

The `trovato_spam` plugin can classify each new comment and publish it, hold it
or mark it as spam. See [Spam](spam.md).

## Permissions

- `administer comments`: use the comments list and its settings, and moderate
  any comment.
- `post comments`: post a comment or a reply.
- `edit own comments`: edit comments you wrote.
- `delete own comments`: delete comments you wrote.
- `skip comment approval`: your comments are published even when the site
  holds new comments for review.
- `set item comment status`: open, close or hide comments on a single item.

The plugin also adds a `comment_moderator` role holding `administer comments`,
`post comments`, `edit own comments` and `skip comment approval`.

## With nothing configured

Comments are open on every content type, threaded, oldest first, and a new
comment is published at once. Who can comment depends on which roles hold
`post comments`.

## More

- [Part 6 of the tutorial](../tutorial/part-06-community.md#step-6-set-how-comments-work)
  sets comment settings, posts, replies and moderates.
