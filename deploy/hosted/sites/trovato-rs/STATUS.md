# trovato.rs on the hosted network: what differs from the standalone site

Checked 2026-12-22 by BG85e on local hosted networks brought up from
`deploy/hosted/studio/compose.yaml`, with kernel release 0.107.0 and with
`main` at `48c0dd2a` (built here, and as published), trovato-site at
`ecca4c93c60613f0241b55c2cdd9ff8369df5a50` (the commit `setup.sh` pinned then) and the
stock theme. The site was loaded with `deploy/aws/scripts/load-network.sh`,
once onto a new network and once over the site the previous `setup.sh` left.
The standalone site for comparison is that same trovato-site commit run
with its own `./scripts/run.sh` (kernel 0.107.0, its own theme).

Checked again on 2026-12-23 by BG117 on a local hosted network with this
branch's kernel, loaded twice with `setup.sh`, and compared page by page with
the same standalone site. The hosted site now has its own theme, `trovato_rs`
(`themes/trovato_rs`, a child of Manuale), so rows 3, 4, 6, 7 and 11 are
closed. The pictures are in `docs/images/bg117/`.

trovato.rs is a stock site: it has no plugin of its own. Front page, docs,
news, Italian pages, redirects and `/llms.txt` come from its config.

Pin moved on 2027-01-01 by C42b, from `ecca4c93c60613f0241b55c2cdd9ff8369df5a50`
to `d3f8f77d02197e9af71256a54ea0faf08d4323bc`. The only changes under `config/`
and `static/` between the two are the text of twelve files: the seven news and
blog posts, `/why` and `/get-started`, and the Italian versions of
`/blog/twenty-fields-one-row`, `/why` and `/get-started`. On that date the seven
posts and `/it/blog/twenty-fields-one-row` were loaded onto https://trovato.rs
on their own, with `trovato config import --site trovato-rs`. `/why`,
`/get-started`, `/it/why` and `/it/get-started` were left out: both English
pages had been edited on the live site. Those four live pages differ from the
pin. So do `/community` and `/performance`, also edited live and not part of this
load. A full load with `setup.sh` replaces all six, the live edits included.

The next run diffs this table: a row that no longer holds is a fix to name, a
new row is a regression. Rank is how much a visitor notices.

## Open

| # | Page or feature | Standalone site | Hosted site `trovato-rs` | What it waits for |
|---|---|---|---|---|
| 5 | Search `/search?q=gather` | 38 results | 9 results: the docs match by title only | Kernel gap: the `item_search_vector` function reads a type's fields from `item_type` and never from `site_item_type`, so the text of a site's own types (`docs`, `news`, `front_page`) is not indexed |
| 8 | `page` and `blog` types | Moderated; `page` has a photo field | The network's `page` and `blog`: neither is moderated, and the photo of the Jeremy Andrews page is placed by the theme, from a static file, and not by a field an editor can change. `setup.sh` leaves `item_type.page.yml` and `item_type.blog.yml` out, and takes `field_photo` out of that page, which would print its id | Kernel gap: a site cannot override a network type. `trovato config import --site` of either file: "item_type 'page' is stored on another site or the network, and an import into a site never writes there" |
| 9 | Registration, and what an account may do | `/user/register` 200; an account may comment, held for review until three are approved | `/user/register` 403: only an account the owner makes signs in, and it may not comment | Kernel gap: `allow_user_registration`, `comment_default_status`, `comment_trust_threshold` and config roles are the network's. Comments stay closed on purpose: with no `comment_default_status` of its own, the site would publish each one at once |
| 10 | Search and alias settings | AI search stages and search statistics off; aliases by pattern | The network's settings: `variable.search.yml` and `variable.pathauto_patterns.yml` are skipped | Kernel gap: both are the network's. An item added on the site needs its alias typed in |
| 12 | Languages | The site's own | The header's switcher offers EN and IT only (BG132): the theme's tile names them, and `setup.sh` gives them to a site whose tile names none, never changing a list the owner saved. Still the network's: every language of it answers on the site (`/de/` is the English page), and loading the site adds Italian to the network: `trovato.site/it/` answers 200 with the English page (308 before) | Kernel gap: languages are the network's |
| 13 | Search page in the browser | Pagefind index | Server results only | By design in `host` mode: one bundle would hold every site's items |
| 14 | Words of the kernel's own on Italian pages | The site has its own comments template, in both languages | Under a post or a page, "Comments", "No comments yet" and "Log in to post a comment", the labels of the contact form, the login page, the colour scheme picker in the footer, and the skip link and region names a screen reader hears, are in English on Italian pages. So is the date of a search result | An Italian catalogue for the kernel's own words. `trovato locale import` is the whole network's, so `setup.sh` loads none |

## Closed since the check of 2026-12-12

| Was | Now |
|---|---|
| Row 3: the stock theme, with no logo, hero, footer or carousel, "front_page / August 1, 2026 / by anonymous" under titles, and pictures running off a phone | Fixed (BG117): the theme `trovato_rs`, which `setup.sh` offers to this site alone and chooses. It has the site's palette in light and dark, its wordmark, front page, listings and footer, and no picture or table is wider than the page |
| Row 4: the docs pages' navigation printed as labelled values | Fixed (BG117): Manuale's tree, "On this page" list and previous and next links, from a `docs` menu `setup.sh` writes in the order of the documentation, with the section's name and "Edit on GitHub" under the title |
| Row 6: listings and menus in English on Italian pages | Fixed (BG117): the theme names the listings, the menu's links and the sections of the documentation in Italian. The kernel's own words: row 14 |
| Row 7: no language switcher | Fixed (BG117): the kernel's switcher in the header, and "Questa pagina in italiano" in the footer. On a listing (`/learn`, `/news`, `/blog`) the switcher goes to the other language's front page, the kernel's fallback |
| Row 11: listing pages with no `h1` | Fixed (BG117): `/learn`, `/news`, `/blog` and `/blog/archive` have one each |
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
