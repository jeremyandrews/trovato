# Series navigation

The `trovato_series` plugin links a series of blog posts together. On a
blog post that belongs to a series, it adds a box saying which part of the
series this is ("Part 2 of 5 in the series ...") with links to the previous and
the next post. A site with multi part articles wants it so readers can follow
them in order.

**On by default:** no. The default applies only when a site first discovers the plugin; turn it on or off at **Plugins** (`/admin/plugins`) or with `trovato plugin enable trovato_series` / `trovato plugin disable trovato_series`.

## Configuring it

The plugin has no settings and no admin screen. It works from one field:

- Add a text field with the machine name `field_series_title` to the
  **Blog Post** type (**Structure, Content types**, `/admin/structure/types`, then the
  type's fields). The `blog` type from `trovato_blog` does not have this field
  until you add it.
- Give every post of one series exactly the same value in that field. A
  translation may translate it: the box shows the translated name, and the posts
  are still matched by the value of the original.

Posts are ordered by when they were created, oldest first. Only blog posts are
looked at, and only published ones.

## Permissions

- `view series navigation`: declared, but the plugin never checks it. Every
  visitor who can see a post sees its series box.

What the box lists does follow item access: a post the visitor may not view is
left out of the count and the links.

## With nothing configured

Nothing is visible. Without a `field_series_title` value on the post, or with
fewer than two visible posts in its series, the plugin adds nothing. If the
lookup fails, a warning goes to the site log and the post is shown without the
box.

The previous and next links point at `/item/<id>`, not at the posts' aliases.

## More

- [Blog posts](blog-posts.md) are what this plugin works on.
