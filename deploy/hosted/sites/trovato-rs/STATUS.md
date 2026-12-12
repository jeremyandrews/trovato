# trovato.rs on the hosted network: what differs from the standalone site

Checked 2026-12-12 by BG45 on the Studio reference install
(`deploy/hosted/studio/`), kernel `a050b1509906d0c24dfd52ec91cb34b09806c72f`
(image `nightly-a050b15`), trovato-site at
`e72e99f69f6206b824c2c0af27f24c62676585e7` (the `catalogue.toml` pin), stock
theme. The standalone site for comparison is that same trovato-site commit run
locally with its own `./scripts/run.sh` (kernel 0.106.0, its own theme).

The next run diffs this table: a row that no longer holds is a fix to name, a
new row is a regression. Rank is how much a visitor notices.

| # | Page or feature | Standalone site | Hosted blog `trovato-rs` | Most likely fix |
|---|---|---|---|---|
| 1 | `trovato_site` plugin | Loads; serves the news type, the front page listing, docs, `/llms.txt`, the sitemap, cron work | Never loads: its manifest at the pin lists `tap_api`, which kernel 0.107 removed (B419e), so the kernel refuses it ("declares unknown tap 'tap_api'") and it is neither installed nor assigned. Every row below marked *(plugin)* follows from this | trovato-site moves to API 0.107 (`tap_page` for its three routes), then bump the pin in `catalogue.toml` |
| 2 | Front page `/` | The site's front page item: hero, feature grid, carousel of sites, news listing | The kernel's stock "Welcome" page under the network's name. The `front_page` item fails to import (type `front_page` comes from the plugin) and `variable.site_front_page` is skipped under `--blog` | *(plugin)*, and a per blog front page setting in config import (BG43a allowlist) |
| 3 | Docs pages `/learn/<slug>` (code highlighting, previous and next) | 37 docs pages, highlighted code, previous and next links | 404 for all 37: the `docs` type comes from the plugin, so every docs item fails to import; their 37 aliases are written and point nowhere | *(plugin)* |
| 4 | `/learn` | Index of every docs page with the filter and jump bar | 200, "The documentation has not been imported yet." | *(plugin)* |
| 5 | Site name and look | "Trovato", trovato.rs theme, logo lockup | "Trovato network", the stock theme; the site's `templates/` and `static/` are deliberately not on the install's search paths | A trovato.rs child theme of a project base theme (later run); a per blog site name |
| 6 | Italian `/it/...` and the language switcher | Italian text, "Questa pagina in italiano" switcher, `hreflang` alternates | `/it/why` answers 200 in English, no switcher, no `hreflang`: the translations are synced by the plugin's cron from `variable.plugin.trovato_site.site_translations`, which is skipped under `--blog` | *(plugin)*; plugin variables in the per blog config allowlist; per blog cron (`tap_cron` is network wide) |
| 7 | Images under `/static/` that content links to | `/static/art/*.svg`, `/static/docs/images/...` 200 | 404 (the get started page shows a broken image) | Theme work: the trovato.rs theme ships them, or content moves them to the blog's files |
| 8 | `page` and `blog` types | `page` has `field_photo` (the photo on the Jeremy Andrews page) and moderation; `blog` has moderation | The network's `page` and `blog`: no photo field, no moderation. `item_type.page.yml` and `item_type.blog.yml` are left out by `setup.sh` because a blog import refuses a file that rewrites a network type | Per blog overrides of a network type, or blog owned types that extend one |
| 9 | `/blog` and `/rss/blog.xml` | Blog listing with its description and feed | Both 404, so the menus' Blog link lands on a 404: `gather_query.blog_listing.yml` (adds the `/blog` canonical URL and feed) is left out for the same reason as row 8; the network's `blog_listing` has no `/blog` route | Two blogs owning a gather of one machine name (listed as not yet per blog) |
| 10 | Search `/search?q=gather` | 38 results | 8 results: the docs and the front page are missing (rows 2, 3); `trovato_search` is disabled on the install, so the server's own search answers | *(plugin)*; the operator enabling `trovato_search` on the network |
| 11 | `/llms.txt`, `/sitemap/pages.xml`, `/learn/raw/<slug>` (the plugin's routes) | 200 | 404, the same page as an unknown path, on every host | *(plugin)* |
| 12 | Cron work | The plugin's `tap_cron` syncs translations, runs gathers and keeps comments off the front page | Nothing for this blog: the plugin is not loaded, and kernel cron is network wide in `host` mode | *(plugin)*, then per blog cron |
| 13 | Canonical link host | `https://trovato.rs/<path>` | `http://trovato-rs.trovato.blog:3100/<path>`: the blog's primary domain, which stays `trovato-rs.trovato.blog` in this run. Navigation links are relative, so `trovato.rs` and the phone's sslip host browse fine | Switching the primary to `trovato.rs` (BG53's `blog domain primary`, on `main` after this install's kernel) |
| 14 | News item byline | Date in English and Italian, no author | "news December 6, 2026 by anonymous": the item has no author on the blog and the stock theme prints one | Theme work, or an author mapped on import |
| 15 | Comment spam check | `trovato_spam` on | `trovato_spam` is disabled on the install, so not on the blog | The operator enabling it on the network |
| 16 | Rerunning `setup.sh` | n/a (the standalone import rewrites all 94 entities on every run) | Not a no op: 36 aliases and the file of `config/`, and the 37 docs aliases, are written again each run (the site's alias files carry no `changed`), and rows 2 and 3 fail again. Blog, domains and plugins report unchanged | The site's files (export them with `changed`) and row 1 |
| 17 | `trovato_site` kept off the network host | n/a | Not observable while row 1 holds. At this install's kernel an `operator_assigned` plugin still runs on `NETWORK_HOST` (`active_here` is true off a blog's host), so once the plugin loads its routes would answer on `trovato.site` | Kernel `ac456f66c` (#597, on `main`): upgrade the install before moving the pin |
| 18 | Listing the blogs a plugin is assigned to | n/a | No CLI command lists them, so `setup.sh` switches `trovato_site` off on `default` (the network host) and on `trovato-rs`, but cannot see an assignment to another blog made earlier by hand | A `trovato blog plugin list` (kernel) |

Works as on the standalone site: `/why`, `/get-started`, `/rust`, `/community`,
`/accessibility`, `/news` and its four items, `/blog/archive`, the header and
footer menus (all 17 links), the contact form at `/contact`, `/sitemap.xml`.
Code blocks render as plain `<pre>` on both; only the docs pages highlight.

Config files skipped under `--blog`, each with the warning it printed: the two
languages ("languages are the network's"), `role.00000000-0000-0000-0000-000000000002.yml`
("config roles are the network's"), and eight variables ("this setting is not
one a blog holds; it is the network's"): `allow_user_registration`,
`comment_default_status`, `comment_trust_threshold`, `pathauto_patterns`,
`plugin.trovato_site.site_base_url`, `plugin.trovato_site.site_translations`,
`search`, `site_front_page`.
