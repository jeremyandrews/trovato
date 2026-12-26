// B629: driving routes on a map, with real tiles and the real roads from one
// house to three towns (scripts/seed-b629.sh). Not part of `npm test`, which
// runs specs/b629.spec.mjs with the tile server answered by the test; run by
// hand against a site seeded with scripts/seed-site.sh, on a machine that
// reaches tile.openstreetmap.org:
//
//   ADMIN_A11Y_BASE=http://localhost:3199 node b629-screenshots.mjs
//
// It writes docs/screenshots/b629/ as an anonymous visitor and runs axe (WCAG
// 2.2 A and AA) on every state it shows. Any violation, a tile that did not
// load, or a route that is not on show fails the run.
import { chromium } from '@playwright/test';
import AxeBuilder from '@axe-core/playwright';
import { fileURLToPath } from 'node:url';
import fs from 'node:fs';

const BASE = process.env.ADMIN_A11Y_BASE || 'http://localhost:3199';
const OUT = process.env.B629_OUT || fileURLToPath(new URL('../../docs/screenshots/b629/', import.meta.url));
const TAGS = ['wcag2a', 'wcag2aa', 'wcag21a', 'wcag21aa', 'wcag22a', 'wcag22aa'];
fs.mkdirSync(OUT, { recursive: true });

const failures = [];
const browser = await chromium.launch();

async function settle(page) {
  await page.waitForFunction(() => !document.querySelector('.leaflet-zoom-anim, .leaflet-pan-anim'));
  await page.waitForFunction(() => [...document.querySelectorAll('.leaflet-tile')].every((t) => t.complete));
  // The line draws itself in over half a second.
  await page.waitForTimeout(900);
  const missing = await page.locator('.leaflet-tile').evaluateAll((all) => all.filter((t) => !t.naturalWidth).length);
  if (missing) failures.push(`${page.url()}: ${missing} tiles did not load`);
}

const pin = (page, name) => page.locator('.map__marker').filter({ hasText: name });

for (const [name, { width, town, by, ...options }] of Object.entries({
  'route-on-hover-1440': { width: 1440, town: 'Siena', by: 'hover' },
  'route-after-tap-390': { width: 390, town: 'Volterra', by: 'tap', hasTouch: true },
  'route-dark-1440': { width: 1440, town: 'Siena', by: 'hover', dark: true },
  'full-page-1440': { width: 1440, town: 'Monteriggioni', by: 'hover', fullPage: true },
})) {
  const { fullPage = false, dark = false, ...context } = options;
  const visit = await browser.newContext({ viewport: { width, height: width < 768 ? 844 : 900 }, ...context });
  const page = await visit.newPage();
  await page.goto(`${BASE}/gather/b629_places`, { waitUntil: 'networkidle' });
  // The reader's own choice: the site's default is light whatever the device.
  if (dark) await page.getByRole('radio', { name: 'Dark' }).check();
  await pin(page, town).waitFor();
  await page.locator('.map__canvas').scrollIntoViewIfNeeded();
  await settle(page);
  await pin(page, town)[by]();
  await settle(page);
  const shown = await page.locator('path.map__line').count();
  const label = await page.locator('.map__route').textContent();
  if (shown !== 1 || !label) failures.push(`${name}: ${shown} routes on show, "${label}"`);
  // Before axe, which scrolls the page as it measures.
  await page.screenshot({ path: `${OUT}${name}.png`, fullPage });
  const results = await new AxeBuilder({ page }).withTags(TAGS).analyze();
  for (const v of results.violations) {
    failures.push(`${name}: ${v.id} (${v.nodes.length}) ${v.nodes.map((n) => n.target.join(' ')).join(', ')}`);
  }
  console.log(`wrote ${name}.png, "${label}", axe: ${results.violations.length} violations`);
  await visit.close();
}
await browser.close();
if (failures.length) {
  console.error(failures.join('\n'));
  process.exit(1);
}
