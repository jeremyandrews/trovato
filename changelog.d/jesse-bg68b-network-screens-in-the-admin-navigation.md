A hosted network's administrator now reaches the network screens from the admin
navigation. On the network host, in `host` mode, a Network group (Blogs, Plugins
per blog) appears in the sidebar, on the dashboard as a card counting the
blogs, the disabled ones, the domains and the plugins offered to blogs, and in
admin search, for whoever holds `administer site`. On a blog's own host and on
a single site the group, its card and its search entries never appear and the
addresses answer the not found page, as before: each registry entry now says
which kind of host it exists on, and every list, including "Who can do this?",
reads it.

A blog's owner can turn the blog's own optional plugins on and off. Blog
plugins, at `/admin/config/plugins` under Configuration on the blog's own host
for members holding `administer blog plugins`, lists the plugins the blog is
offered: each `blog_choice` plugin with a turn on or off button, each
`required` plugin as on and locked. A plugin the network keeps to itself or
assigns by hand is never listed, and a crafted post naming one is refused with
the words an unknown plugin gets. Turning a plugin off asks first and says that
its pages and tiles stop while its data stays. A policy the operator changes
between the page and the save refuses that plugin with a message.
