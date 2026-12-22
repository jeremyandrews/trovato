# trovato.rs on the hosted network: what differs from the standalone site

Checked 2026-12-22 by BG85e on local hosted networks brought up from
`deploy/hosted/studio/compose.yaml`, with kernel release 0.107.0 and with
`main` at `48c0dd2a` (built here, and as published), trovato-site at
`ecca4c93c60613f0241b55c2cdd9ff8369df5a50` (the commit `setup.sh` pins) and the
stock theme. The site was loaded with `deploy/aws/scripts/load-network.sh`,
once onto a new network and once over the site the previous `setup.sh` left.
The standalone site for comparison is that same trovato-site commit run
with its own `./scripts/run.sh` (kernel 0.107.0, its own theme).

trovato.rs is a stock site: it has no plugin of its own. Front page, docs,
news, Italian pages, redirects and `/llms.txt` come from its config.

The next run diffs this table: a row that no longer holds is a fix to name, a
new row is a regression. Rank is how much a visitor notices.

## Open

| # | Page or feature | Standalone site | Hosted site `trovato-rs` | What it waits for |
|---|---|---|---|---|
| 3 | Look | trovato.rs theme: logo, hero, footer, the carousel's script | The stock theme. The front page, docs and news items print "front_page / August 1, 2026 / by anonymous" under the title, and the gallery is a plain list. A picture wider than the page runs off it, on a phone most of all: the stock theme sets no width on images in the text (seen by BG85h, once the images loaded) | A trovato.rs theme. `TEMPLATES_DIR` is install wide, so the site's templates stay out |
| 4 | Docs pages' navigation | Previous and next links, section, "Edit on GitHub" | The page and its highlighted code render; after them the navigation fields print as labelled values ("Previous title: Read me first", "Raw markdown: ...") | Row 3: the site's `item--docs.html` places those fields |
| 5 | Search `/search?q=gather` | 38 results | 9 results: the docs match by title only | Kernel gap: the `item_search_vector` function reads a type's fields from `item_type` and never from `site_item_type`, so the text of a site's own types (`docs`, `news`, `front_page`) is not indexed |
| 6 | Italian: listings and menus | "Impara", "Notizie", "Perché" | Items are Italian, with `hreflang`; `/it/learn` and `/it/news` are titled "Learn" and "News", and the menu mixes both languages | Row 3: the site's templates carry those words. A gather's label and a menu link's title have no translation in config |
| 7 | Language switcher | "Questa pagina in italiano" | None | Row 3, or the kernel's language switcher tile placed on the site |
| 8 | `page` and `blog` types | Moderated; `page` has a photo field | The network's `page` and `blog`: neither is moderated, and the Jeremy Andrews page has no photo. `setup.sh` leaves `item_type.page.yml` and `item_type.blog.yml` out, and takes `field_photo` out of that page, which would print its id | Kernel gap: a site cannot override a network type. `trovato config import --site` of either file: "item_type 'page' is stored on another site or the network, and an import into a site never writes there" |
| 9 | Registration, and what an account may do | `/user/register` 200; an account may comment, held for review until three are approved | `/user/register` 403: only an account the owner makes signs in, and it may not comment | Kernel gap: `allow_user_registration`, `comment_default_status`, `comment_trust_threshold` and config roles are the network's. Comments stay closed on purpose: with no `comment_default_status` of its own, the site would publish each one at once |
| 10 | Search and alias settings | AI search stages and search statistics off; aliases by pattern | The network's settings: `variable.search.yml` and `variable.pathauto_patterns.yml` are skipped | Kernel gap: both are the network's. An item added on the site needs its alias typed in |
| 11 | Heading of a listing page | `h1` | `h2`: `/learn`, `/news`, `/blog`, `/blog/archive` have no `h1` | The stock gather template |
| 12 | Languages | The site's own | Loading the site adds Italian to the network: `trovato.site/it/` answers 200 with the English page (308 before) | Kernel gap: languages are the network's |
| 13 | Search page in the browser | Pagefind index | Server results only | By design in `host` mode: one bundle would hold every site's items |

## Closed since the last check (2026-12-12)

| Was | Now |
|---|---|
| Row 1: images and files under `/static/` that content links to answered 404, the front page's among them | Fixed (BG85h): `setup.sh` imports the site's images and documents with `trovato site static import`, and they answer on the site's own addresses only. A kernel without that command loads the rest and names the static files as left out |
| Row 2: `/learn/raw/<slug>` redirected to `/static/docs/raw/<slug>.md`, which answered 404 | Fixed (BG85h): the markdown is among those files |
| Loading the site put the network's languages in the site's order | Fixed (BG85h): `setup.sh` adds only a language the network lacks, after the ones it has |
| `trovato_site` plugin does not load, is kept off the main site, and its sites cannot be listed | No longer applies: the site has no plugin |
| Front page is the kernel's "Welcome" page | Fixed: the `front_page` type and the item load, and `site_front_page` is the site's own. `setup.sh` gives the page's two fields, bare HTML strings that a stock template prints escaped, the text format the docs have |
| 37 docs pages 404, `/learn` empty | Fixed: the `docs` type is config |
| `/it/...` in English, no `hreflang` | Fixed: translations are config. Listings and menus: row 6 |
| Site named "Trovato network" | Fixed: `config/variable.site_name.yml` and `variable.site_slogan.yml` beside `setup.sh`, which the standalone site gets from its installer |
| `/blog` and `/rss/blog.xml` 404 | Fixed: `gather_query.blog_listing.yml` is loaded as `site.blog_listing`, with the `/blog` alias beside `setup.sh`. The network's `blog_listing` is untouched |
| `/llms.txt`, the listings' sitemap and `/learn/raw/<slug>` 404 | Fixed: config variable, kernel route, redirects. The sitemaps list the same addresses as the standalone site |
| Cron work of the plugin | No longer applies: nothing on the site needs it |
| Canonical links name `trovato-rs.trovato.site` | Fixed: `setup.sh` makes `trovato.rs` the primary domain |
| `trovato_search`, `trovato_spam` and `trovato_contact` disabled on the install | Fixed: `setup.sh` enables a plugin the network does not run as `operator_assigned`, for this site alone, and opens the contact form to the site's visitors |
| A rerun writes every alias again, and fails | Fixed: a rerun reports the site's config and docs unchanged, apart from the photo's file record (and, on a site loaded by the old `setup.sh`, the `news` type's owner), written again with the same content |

A site loaded by the previous `setup.sh` holds three gathers named
`trovato_site.*`. One claims `/rss/news.xml`, which refuses the new config, so
`setup.sh` empties all three first. Delete them at `/admin/gather` on the
site when convenient.

Config files skipped under `--site`, each with the warning it prints: the two
languages, `role.00000000-0000-0000-0000-000000000002.yml` and five variables:
`allow_user_registration`, `comment_default_status`,
`comment_trust_threshold`, `pathauto_patterns`, `search`.
