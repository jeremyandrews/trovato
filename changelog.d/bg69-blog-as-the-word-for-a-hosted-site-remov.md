A hosted site is a site, not a blog, everywhere, and the old names are gone
with no alias: `trovato blog` is `trovato site`, `--blog` is `--site`,
`trovato plugin blog-tables` is `trovato plugin site-tables`, and
`/admin/network/blogs` is `/admin/network/sites`. The permissions
`administer blog gathers`, `item types`, `members`, `plugins` and
`text formats` and `view own blog mail` are renamed to `site` (a role
holding both names keeps one grant, and `trovato site role add` refuses an
old name); the tables
`blog_item_type`, `blog_text_format` and `plugin_blog_policy` are
`site_item_type`, `site_text_format` and `plugin_site_policy`, with their
indexes, constraints, triggers and functions (four plugins re-create
their tenant trigger functions by a new migration), and the policy `blog_choice` is
`site_choice`. The variables `MAIL_BLOG_*` and `QUEUE_BLOG_CONCURRENCY_CAP` are
`MAIL_SITE_*` and `QUEUE_SITE_CONCURRENCY_CAP`. A plugin manifest declares
`[capabilities] site_tables`, and one still declaring `blog_tables` is refused
at load. User facing text says the main site where it said the network host.
The migration is incompatible with the previous release, so the upgrade needs
downtime (UPGRADING.md). A guard test fails when blog names a hosted site again
in the CLI help, admin screens, translations, later migrations, manifest keys,
sources or docs; the blog content type, Trovato Blog and third party text keep
the word.
