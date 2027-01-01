# Blog posts

The `trovato_blog` plugin gives the site a **Blog Post** content type (`blog`)
with a required **Body** and any number of **Tags**, and a listing of posts at
`/blog`. Each author and each tag gets a listing too, and every listing has an
RSS and an Atom feed. A site wants it for news, announcements or any run of dated blog posts,
without building the type and the gather by hand.

**On by default:** yes. The default applies only when a site first discovers the plugin; turn it on or off at **Plugins** (`/admin/plugins`) or with `trovato plugin enable trovato_blog` / `trovato plugin disable trovato_blog`.

## Configuring it

The plugin has no settings screen. What it sets up you change with the kernel's
own screens:

- The type and its fields: **Structure, Content types** (`/admin/structure/types`).
- The listing: the `blog_listing` gather, newest published post first, ten to a
  page. `/blog` is an alias for it.
- Per author and per tag: `/blog/author/<name>` and `/blog/tag/<slug>`, where
  the slug is a tag in the kernel's **Tags** category. An unknown name or slug
  answers 404.
- Feeds: `/blog/feed.xml` (RSS) and `/blog/feed.atom` (Atom), and the same
  under each author and tag address, 20 posts each. Each entry carries the
  whole post as well as its summary, so a feed reader shows it in full. To send
  the summary alone, edit the `blog_listing` gather (**Structure, Gathers**,
  `/admin/gather`) and untick **Each entry carries the full text** in its Feed section.

Posts are written at **Content, Add content, Blog Post**.

## Permissions

- `view blog content`: view unpublished blog posts.
- `create blog content`: create blog posts.
- `edit blog content`: edit any blog post.
- `delete blog content`: delete any blog post.

A signed in author may always view, edit and delete their own posts, drafts
included, without these.

## With nothing configured

It works at once: the type is there to write in, and `/blog` lists published
posts, showing "No blog posts yet." until there is one. The plugin also
declares a menu link to `/blog` for anyone with `access content`.

## More

- [Building your first site](../building-your-first-site.md) writes posts, visits the listing and says which templates draw them.
- [Series navigation](series.md) links the posts of a series together.
