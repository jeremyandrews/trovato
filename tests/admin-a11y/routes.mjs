// The pages to check: every GET route in docs/admin/inventory.md's kernel
// table. A route with a parameter is opened at an address found by following
// links from the page that lists it (its path up to the parameter). Only the
// routes in EXPECTED_UNSEEDED may go unopened, each for the reason given: any
// other route with no address found fails, so a listing that stops linking to
// its pages cannot quietly drop them from the checks.
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const here = path.dirname(fileURLToPath(import.meta.url));
const doc = fs.readFileSync(path.join(here, '../../docs/admin/inventory.md'), 'utf8');
const kernel = doc.split('<!-- kernel routes -->')[1].split('<!-- end kernel routes -->')[0];

/** Not pages: images and JSON endpoints. */
const NOT_PAGES = new Set(['/admin/appearance/{theme}/screenshot', '/admin/config/image-styles/preview', '/admin/appearance/customise/accent', '/admin/stage/current', '/admin/embed/status', '/admin/search/suggest', '/admin/structure/menus/{menu}/pages']);

export const routes = kernel
  .split('\n')
  .filter((l) => l.startsWith('| `/admin'))
  .map((l) => {
    // The table's own pipes, not the escaped ones inside a cell.
    const cells = l.split(/(?<!\\)\|/).slice(1, -1).map((c) => c.trim());
    // A route the kernel serves only while a plugin is enabled says so in
    // its gate column.
    const plugin = (cells[5] || '').match(/plugin (\w+) enabled/);
    // A hosted network's own site screens exist only on its main site in
    // `host` mode, and a site's own plugin screen only on a site's host; the seeded site is a single site, where they are the not
    // found page. Their axe check is the host mode screenshot run's
    // (docs/tutorial/images/screenshot.mjs with AXE=1, docs/images/bg4/).
    const hostOnly = /main site in `host` mode|site's own host in `host` mode|every host but the main site/.test(cells[5] || '');
    return { path: cells[0].replaceAll('`', ''), methods: cells[1], group: cells[2], plugin: plugin ? plugin[1] : null, hostOnly };
  })
  .filter((r) => /GET/.test(r.methods) && !NOT_PAGES.has(r.path) && !r.hostOnly);

/**
 * The routes the generated site has nothing to open for, and why. Any other
 * parameterised route must be found; one listed here that is found is
 * checked like any other.
 */
export const EXPECTED_UNSEEDED = new Map([
  ['/admin/content/files/{id}', 'no file is uploaded'],
  ['/admin/structure/records/{type}', 'no record type is defined'],
  ['/admin/structure/records/{type}/{id}', 'no record type is defined'],
  ['/admin/structure/tiles/{id}/edit', 'no tile is placed'],
  ['/admin/structure/tiles/{id}/delete', 'no tile is placed'],
  ['/admin/people/rules/{id}/edit', 'no access rule is defined'],
  ['/admin/people/rules/{id}/delete', 'no access rule is defined'],
  ['/admin/system/ai-providers/{id}/edit', 'no AI provider is configured'],
  ['/admin/system/ai-providers/{id}/delete', 'no AI provider is configured'],
  ['/admin/config/formats/{format}/delete', 'the built-in text formats cannot be deleted'],
  ['/admin/config/redirects/{id}/edit', 'no redirect is defined'],
  ['/admin/config/redirects/{id}/delete', 'no redirect is defined'],
  ['/admin/config/oauth/{id}/revoke', 'no app has registered itself'],
  ['/admin/config/webhooks/{id}/edit', 'no webhook endpoint is defined'],
  ['/admin/config/webhooks/{id}/delete', 'no webhook endpoint is defined'],
  ['/admin/config/webhooks/{id}/deliveries', 'no webhook endpoint is defined'],
  ['/admin/reports/timers/{id}/edit', 'no timer is set'],
  ['/admin/reports/timers/{id}/{action}', 'no timer is set'],
  ['/admin/reports/mail/{id}', 'the site has no mail configured, so no message is queued'],
  ['/admin/proposals/{id}', 'no agent or assistant has proposed a write on the generated site'],
  ['/admin/plugins/{name}/settings', 'the generated site enables no plugin that declares a setting'],
]);

/**
 * The plugins the generated site installs (scripts/seed-plugins.txt, which
 * seed-site.sh reads too). A 404 from one of their pages is a failure; only
 * another plugin's page may be absent because the plugin is off.
 */
export const SEEDED_PLUGINS = new Set(
  fs.readFileSync(path.join(here, 'scripts/seed-plugins.txt'), 'utf8').split(/\s+/).filter(Boolean),
);

/** Routes whose instances are linked from another page than their parent path. */
const LISTED_ON = {
  // The menu scripts/seed-site.sh imports with links in it; the menus listed
  // before it have none.
  '/admin/structure/menus/{menu}/{id}/edit': '/admin/structure/menus/partner_links',
  '/admin/structure/menus/{menu}/{id}/delete': '/admin/structure/menus/partner_links',
  // The entries plugins put in the main menu.
  '/admin/structure/menus/{menu}/override': '/admin/structure/menus/main',
  // The one item scripts/seed-translation.sh translates (BG167d). Its older
  // Italian version links its comparison with the current one.
  '/admin/content/{id}/translate/{lang}': '/admin/content/01a2b167-0000-7000-8000-000000000001/translate',
  '/admin/content/{id}/translate/{lang}/revisions': '/admin/content/{id}/translate/{lang}',
  '/admin/content/{id}/translate/{lang}/delete-for-good': '/admin/content/{id}/translate/{lang}',
  '/admin/content/{id}/translate/{lang}/revisions/{rev_id}': '/admin/content/{id}/translate/{lang}/revisions',
  '/admin/content/{id}/translate/{lang}/revisions/compare': '/admin/content/01a2b167-0000-7000-8000-000000000001/translate/it/revisions/01a2b167-0000-7000-8000-000000000021',
  // Only a shipped type the site has changed offers it, from its edit page. The
  // seeded site has changed one, the page type (fixtures/bg57s5).
  '/admin/structure/types/{type}/restore': '/admin/structure/types/page/edit',
  // The same of a gather: the seeded site has changed one (fixtures/bg57s7).
  '/admin/gather/{id}/restore': '/admin/gather/core.all_items/edit',
  // Only a type whose search weights the site set offers it: the page type again.
  '/admin/structure/types/{type}/search/restore': '/admin/structure/types/page/search',
  // An image set's pages are linked from the image styles list, beside the
  // styles (B478h).
  '/admin/config/image-styles/sets/{name}/edit': '/admin/config/image-styles',
  '/admin/config/image-styles/sets/{name}/delete': '/admin/config/image-styles',
  '/admin/structure/tags/{id}/edit': '/admin/structure/categories/{id}/tags',
  '/admin/structure/tags/{id}/delete': '/admin/structure/categories/{id}/tags',
  // A stage's compare, discard and publish result pages are linked from its
  // review page, not from a page at their own path's head. The stage is
  // Spring campaign, which scripts/seed-stages.sh fills with one of every
  // kind of change and publishes once; another stage may hold nothing.
  '/admin/content/stages/{stage}/compare/{key}': '/admin/content/stages/01a2b430-0000-7000-8000-00000000000a',
  '/admin/content/stages/{stage}/discard/{key}': '/admin/content/stages/01a2b430-0000-7000-8000-00000000000a',
  '/admin/content/stages/{stage}/publishes/{id}': '/admin/content/stages/01a2b430-0000-7000-8000-00000000000a',
  // Its first publish changed a Live item; the result page links the
  // comparison of Live before and after.
  '/admin/content/stages/{stage}/publishes/{id}/compare/{item}': '/admin/content/stages/{stage}/publishes/{id}',
  // The result page offers the undo of its publish (B432).
  '/admin/content/stages/{stage}/publishes/{id}/undo': '/admin/content/stages/{stage}/publishes/{id}',
};

/** Routes that open nothing without their query: it is kept from the link. */
const WITH_QUERY = new Set(['/admin/content/{id}/translate/{lang}/revisions/compare', '/admin/structure/menus/{menu}/override']);

/** Pages that link to no instance of a route, and where one is found. */
const SOURCES = {
  '/admin/users/{user_id}/sessions': '/admin/people/{id}/edit',
  '/admin/people/{id}/cancel': '/admin/people/{id}/delete',
  '/admin/content/{id}/translate': '/admin/content/{id}/edit',
  '/admin/content/media/{id}/delete': '/admin/content/media/{id}/edit',
  '/admin/structure/types/{type}/search': '/admin/structure/types/{type}/edit',
  '/admin/structure/types/{type}/access': '/admin/structure/types/{type}/fields',
  '/admin/structure/categories/{id}/tags/add': '/admin/structure/categories/{id}/tags',
  '/admin/system/ai-budgets/user/{id}': '/admin/people/{id}/edit',
};

/**
 * Routes whose first listed instance may refuse to open: the people list
 * starts with the signed-in administrator, whose own account the delete page
 * refuses. The first listed instance that opens is taken instead.
 */
const FIRST_THAT_OPENS = new Set(['/admin/people/{id}/delete']);

const toRegex = (pattern) => new RegExp('^' + pattern.replace(/\{[^}]+\}/g, '[^/?#]+') + '$');
const resolved = new Map();

/** Why the last lookup of a pattern found nothing, for the failure message. */
const misses = new Map();

/** The links on `address`, retried: a listing that answers anything but 200
 * three times running is reported, not taken as listing nothing. */
async function linksOn(page, address, withQuery = false) {
  let status = 0;
  for (let attempt = 0; attempt < 3; attempt++) {
    const response = await page.goto(address).catch(() => null);
    status = response ? response.status() : 0;
    if (status === 200) {
      const hrefs = await page.$$eval('a[href]', (as) => as.map((a) => a.getAttribute('href')));
      return hrefs.map((h) => h.split(withQuery ? '#' : /[?#]/)[0]);
    }
    await page.waitForTimeout(500);
  }
  misses.set(address, `${address} answered ${status || 'nothing'}`);
  return [];
}

/** A concrete address for `pattern`, or null. */
async function concrete(page, pattern) {
  if (!pattern.includes('{')) return pattern;
  if (resolved.has(pattern)) return resolved.get(pattern);
  let found = null;
  if (SOURCES[pattern]) {
    // The sibling's parameter values, in order, put into this pattern.
    const sibling = SOURCES[pattern];
    const source = await concrete(page, sibling);
    if (source) {
      const values = sibling.split('/').map((p, i) => (p.startsWith('{') ? source.split('/')[i] : null)).filter(Boolean);
      let i = 0;
      const candidate = pattern.replace(/{[^}]+}/g, () => values[i++]);
      const response = await page.goto(candidate);
      if (response && response.status() === 200) found = candidate;
    }
  } else if (LISTED_ON[pattern]) {
    const listing = await concrete(page, LISTED_ON[pattern]);
    if (listing) {
      const full = toRegex(pattern);
      const links = await linksOn(page, listing, WITH_QUERY.has(pattern));
      found = links.find((h) => full.test(h.split('?')[0])) || null;
    }
  } else {
    const parts = pattern.split('/');
    let last = -1;
    parts.forEach((p, i) => { if (p.startsWith('{')) last = i; });
    const listing = await concrete(page, parts.slice(0, last).join('/') || '/admin');
    if (listing) {
      const full = toRegex(pattern);
      let links = await linksOn(page, listing);
      found = links.find((h) => full.test(h)) || null;
      if (found && FIRST_THAT_OPENS.has(pattern)) {
        found = null;
        for (const candidate of [...new Set(links.filter((h) => full.test(h)))].slice(0, 5)) {
          const response = await page.goto(candidate);
          if (response && response.status() === 200) {
            found = candidate;
            break;
          }
        }
      }
      // A listing that loaded but showed no such link is read once more:
      // a page the site was still settling (a cache being refilled) has
      // been seen to list none once.
      if (!found && links.length) {
        await page.waitForTimeout(1000);
        links = await linksOn(page, listing);
        found = links.find((h) => full.test(h)) || null;
      }
      if (!found) {
        // A link to the instance itself, then the rest of the path.
        const head = toRegex(parts.slice(0, last + 1).join('/'));
        const base = links.find((h) => head.test(h));
        if (base) {
          const candidate = [base, ...parts.slice(last + 1)].join('/');
          const response = await page.goto(candidate);
          if (response && response.status() === 200) found = candidate;
        }
      }
    }
  }
  // Only a found address is remembered; a miss is looked up again next time.
  if (found) resolved.set(pattern, found);
  else if (!misses.has(pattern)) misses.set(pattern, 'its listing links to none');
  return found;
}

/** Why no address was found for `pattern`. */
export function whyNoAddress(pattern) {
  const listingProblem = [...misses.entries()].find(([k]) => !k.includes('{') && pattern.startsWith(k));
  return listingProblem ? listingProblem[1] : misses.get(pattern) || 'its listing links to none';
}

/** The address to open for `route`, or null when nothing seeded matches. */
export async function addressFor(page, route) {
  return concrete(page, route.path);
}
