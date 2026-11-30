The Ritrovo tutorial is rewritten as one story against today's kernel. A
reader with an empty machine and Docker runs the published image
`ghcr.io/jeremyandrews/trovato:nightly-cad74d6`, clones Ritrovo at
`f48b9a10ea42b81746d2665500c578d8345ec7a1`, builds its plugins, and points
`PLUGINS_DIR`, `TEMPLATES_DIR` and `STATIC_DIR` at the checkout. Nine parts take
the site from the installer to a production shaped Ritrovo with 5,689 real
conferences, each step run in order from a clean machine: a content type and a
gather, the importer and its queue, templates and tiles, stages, roles,
moderation and revisions, the submission form and rich text, accounts, comments
and passkeys, Italian content, addresses and interface strings (Part 7 imports
Ritrovo's `it.po` with `trovato locale import`), production settings, backups,
upgrades and deployment, and search, AI providers with no key, budgets and the
MCP server. A new Part 10 collects the rules, each pointing at the code that
makes it one. Every Ritrovo file the text shows is quoted verbatim from that
commit, and every output it quotes is what the image printed.

The old text described kernel builds from source, a committed importer and a
configuration copy that are gone, and screens from before the B199 admin
redesign. The tutorial now names the newer nightly instead of Ritrovo's pinned
`nightly-3a3572d`, because running every step on the pinned image found forms
that could not be used; the fixes are in #371 and #372, and Ritrovo's plugins,
built for kernel API 0.106, load on it unchanged.

Every screenshot is new, taken from the site the tutorial builds with
`docs/tutorial/images/screenshot.mjs` and the shot list beside it
(`shots.json`), signed in as the account the text names; the images no part
references are deleted, and `images/part-ai/` is `images/part-09/`. The agent
recipes in `docs/tutorial/recipes/` follow the new parts and
`recipes/sync-check.sh` passes. `docs/tutorial/FEATURE-MAP.md` is regenerated
against `cad74d6`, and `docs/building-your-first-site.md` links the new
headings.
