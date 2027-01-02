# Plugins

Every feature plugin that ships in `plugins/`, whether a new site has it on, and
where its page is. A plugin's default applies only the first time a site
discovers it: a new install turns on the plugins marked on, minus any named in
`DISABLED_PLUGINS`, and an existing site keeps whatever it has. Turn a plugin on
or off at **Plugins** (`/admin/plugins`) or with `trovato plugin enable <name>`
and `trovato plugin disable <name>`.

## On for a new site

| Plugin | What it does | Page |
|---|---|---|
| `trovato_ai` | AI assist on edit forms and AI field rules, through the site's AI providers | [AI](ai.md) |
| `trovato_audit_log` | A record of who changed content, accounts and permissions | [Audit log](audit-log.md) |
| `trovato_blog` | A blog content type with tags, and `/blog` | [Blog posts](blog-posts.md) |
| `trovato_captcha` | Cloudflare Turnstile on public forms, once an operator chooses it and sets its keys | [CAPTCHA](captcha.md) |
| `trovato_categories` | Categories and their terms | [Categories](categories.md) |
| `trovato_comments` | Threaded comments with moderation | [Comments](comments.md) |
| `trovato_config_translation` | Stores translations of configuration | [Configuration translation](config-translation.md) |
| `trovato_content_locking` | Stops two editors changing one item at once | [Content locking](content-locking.md) |
| `trovato_content_translation` | Translations of an item's fields | [Content translation](content-translation.md) |
| `trovato_image_styles` | Resized copies of images, made on demand | [Image styles](image-styles.md) |
| `trovato_locale` | Translations of the interface's strings | [Interface translation](locale.md) |
| `trovato_media` | Media types and the media permissions | [Media items](../media.md) |
| `trovato_page_builder` | Visual page composition | [Page builder](../page-builder.md) |
| `trovato_redirects` | Redirects from old addresses to new ones | [Redirects](redirects.md) |
| `trovato_scheduled_publishing` | Publish and unpublish items at a set time | [Scheduled publishing](../scheduled-publishing.md) |
| `trovato_search` | The browser search index (Pagefind), built at cron | [Search](search.md) |
| `trovato_seo` | Structured data (JSON-LD) on item pages | [SEO](seo.md) |
| `trovato_spam` | AI classification of new comments as spam or not | [Spam moderation](spam.md) |
| `trovato_webhooks` | Signed messages to other systems when content changes | [Webhooks](webhooks.md) |

## Off for a new site

| Plugin | What it does | Page |
|---|---|---|
| `goose` | Content types and roles for recording load test runs | [Goose](goose.md) |
| `trovato_block_editor` | Editor.js editing for block fields | [Block editor](../block-editor/user-guide.md) |
| `trovato_book` | Ordered page trees with previous, up and next links | [Books](book.md) |
| `trovato_cdn_purge_cloudflare` | Purges changed pages from Cloudflare's cache | [Cloudflare cache purge](cdn-purge-cloudflare.md) |
| `trovato_cdn_purge_http` | Purges changed pages through a plain HTTP request | [HTTP cache purge](cdn-purge-http.md) |
| `trovato_contact` | A contact form for visitors | [Contact form](contact.md) |
| `trovato_doc_ingest` | Turns an uploaded document into a Markdown field | [Document ingest](../doc-ingest.md) |
| `trovato_display_example` | The worked example of a plugin adding a spread, a look, a lens layout and a lens preset as data, and a live page builder block; not enabled by default | [README](../../plugins/trovato_display_example/README.md) |
| `trovato_geo_nominatim` | Geocoding through OpenStreetMap's Nominatim | [Nominatim geocoding](geo-nominatim.md) |
| `trovato_groups` | Group pages and memberships | [Groups](../groups.md) |
| `trovato_mail_postmark` | Sends the site's mail through Postmark | [Postmark mail](mail-postmark.md) |
| `trovato_message_twilio` | Sends the site's text messages through Twilio | [Twilio messages](message-twilio.md) |
| `trovato_oauth2` | An OAuth 2.1 authorization server, so MCP clients can connect with only the site's address | [OAuth2](oauth2.md) |
| `trovato_oidc_login` | Sign in with an external identity provider | [External login](../external-login.md) |
| `trovato_semantic` | Semantic search through item embeddings | [Semantic search](semantic.md) |
| `trovato_series` | Previous and next links through a series of blog posts | [Series](series.md) |

Not listed: the `test_*` plugins, which exist for the test suite, and the
reference plugins (`trovato_field_access_ref`, `trovato_field_kind_ref`,
`trovato_record_ref`, `trovato_recovery_ref`), which show plugin authors how a
tap is written and are not meant for a production site. Writing a plugin of
your own is in [plugin development](../plugin-development.md).
