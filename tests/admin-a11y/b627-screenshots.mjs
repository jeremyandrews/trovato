// B627: a movable map on OpenStreetMap tiles, with real tiles and real
// places (scripts/seed-b627.sh: the B547 places' item pages through the
// `map` look, and test_plugin_api's /tpa/map with four places). Not part of
// `npm test`, which runs specs/b627.spec.mjs with the tile server answered
// by the test; run by hand against a site seeded with scripts/seed-site.sh,
// on a machine that reaches tile.openstreetmap.org:
//
//   ADMIN_A11Y_BASE=http://localhost:3199 node b627-screenshots.mjs
//
// It writes docs/screenshots/b627/ as an anonymous visitor and runs axe
// (WCAG 2.2 A and AA) on every state it shows. Any violation fails the run.
import { chromium } from 'playwright';
import AxeBuilder from '@axe-core/playwright';
import { fileURLToPath } from 'node:url';
import fs from 'node:fs';

const BASE = process.env.ADMIN_A11Y_BASE || 'http://localhost:3199';
const OUT = process.env.B627_OUT || fileURLToPath(new URL('../../docs/screenshots/b627/', import.meta.url));
const TAGS = ['wcag2a', 'wcag2aa', 'wcag21a', 'wcag21aa', 'wcag22a', 'wcag22aa'];
const PLACE = '/item/b5470000-0000-4000-8000-000000000302';
fs.mkdirSync(OUT, { recursive: true });

const failures = [];

async function axe(page, label) {
  const results = await new AxeBuilder({ page }).withTags(TAGS).analyze();
  for (const v of results.violations) {
    failures.push(`${label}: ${v.id} (${v.nodes.length}) ${v.nodes.map((n) => n.target.join(' ')).join(', ')}`);
  }
  console.log(`axe ${label}: ${results.violations.length} violations`);
}

async function open(browser, path, width, { blockScripts = false } = {}) {
  const context = await browser.newContext({ viewport: { width, height: width < 768 ? 844 : 900 } });
  const page = await context.newPage();
  // The site's scripts refused, as a visitor without script sees it.
  if (blockScripts) await page.route(/\.m?js(\?|$)/, (route) => route.abort());
  await page.goto(`${BASE}${path}`, { waitUntil: 'networkidle' });
  if (!blockScripts) {
    await page.locator('.map--drawn').first().waitFor();
    // Every tile in view has arrived.
    await page.waitForFunction(() => [...document.querySelectorAll('.leaflet-tile')].every((t) => t.complete));
    await page.waitForTimeout(400);
  }
  return { context, page };
}

async function shoot(page, name, { full = false } = {}) {
  const map = page.locator('[data-behaviour="map"]').first();
  if (full) await page.screenshot({ path: `${OUT}${name}.png`, fullPage: true });
  else await map.screenshot({ path: `${OUT}${name}.png` });
  console.log(`wrote ${name}.png`);
}

const browser = await chromium.launch();

for (const width of [390, 1440]) {
  const { context, page } = await open(browser, PLACE, width);
  await axe(page, `one place at ${width}`);
  await shoot(page, `look-one-place-${width}`);
  await context.close();
}

{
  const { context, page } = await open(browser, PLACE, 1440);
  await shoot(page, 'full-page-1440', { full: true });
  await context.close();
}

for (const width of [390, 1440]) {
  const { context, page } = await open(browser, '/tpa/map', width);
  await axe(page, `plugin page at ${width}`);
  await shoot(page, `plugin-page-${width}`);
  await page.getByRole('button', { name: '3 Monteriggioni' }).click();
  await page.locator('.leaflet-popup').waitFor();
  await page.waitForTimeout(400);
  await axe(page, `popup open at ${width}`);
  await shoot(page, `several-places-popup-${width}`);
  await context.close();
}

for (const width of [390, 1440]) {
  const { context, page } = await open(browser, '/tpa/map', width, { blockScripts: true });
  await axe(page, `no script at ${width}`);
  await shoot(page, `no-script-${width}`);
  await context.close();
}

await browser.close();
if (failures.length) {
  console.error(failures.join('\n'));
  process.exit(1);
}
