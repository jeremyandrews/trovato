// B666: a map's card opened by a mouse resting on its pin, with real tiles, on
// test_plugin_api's page /tpa/map?routes (four places, two with a route). Not
// part of `npm test`, which runs specs/b666.spec.mjs with the tile server
// answered by the test; run by hand against a site seeded with
// scripts/seed-site.sh, on a machine that reaches tile.openstreetmap.org:
//
//   ADMIN_A11Y_BASE=http://localhost:3199 node b666-screenshots.mjs
//
// It writes docs/images/b666/ as an anonymous visitor and runs axe (WCAG 2.2 A
// and AA) on each. Any violation, a tile that did not load, or a card or route
// that is not on show fails the run.
import { chromium } from '@playwright/test';
import AxeBuilder from '@axe-core/playwright';
import { fileURLToPath } from 'node:url';
import fs from 'node:fs';

const BASE = process.env.ADMIN_A11Y_BASE || 'http://localhost:3199';
const OUT = fileURLToPath(new URL('../../docs/images/b666/', import.meta.url));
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

for (const width of [1440, 390]) {
  for (const scheme of ['light', 'dark']) {
    const name = `card-on-hover-${width}-${scheme}`;
    const visit = await browser.newContext({ viewport: { width, height: width < 768 ? 844 : 900 } });
    const page = await visit.newPage();
    await page.goto(`${BASE}/tpa/map?routes`, { waitUntil: 'networkidle' });
    // The reader's own choice: the site's default is light whatever the device.
    if (scheme === 'dark') await page.getByRole('radio', { name: 'Dark' }).check();
    await page.locator('.map__canvas').evaluate((c) => c.scrollIntoView({ block: 'center', behavior: 'instant' }));
    await settle(page);
    await page.locator('.map__marker').filter({ hasText: 'Monteriggioni' }).hover();
    await settle(page);
    const card = await page.locator('.leaflet-popup').textContent();
    if (!card.includes('Monteriggioni') || !card.includes('1 h 10 min')) failures.push(`${name}: the card says "${card}"`);
    if ((await page.locator('path.map__line').count()) !== 1) failures.push(`${name}: no route on show`);
    // Before axe, which scrolls the page as it measures.
    await page.screenshot({ path: `${OUT}${name}.png` });
    const { violations } = await new AxeBuilder({ page }).withTags(TAGS).analyze();
    for (const v of violations) failures.push(`${name}: ${v.id} ${v.nodes.map((n) => n.target.join(' ')).join(', ')}`);
    console.log(`wrote ${name}.png, axe: ${violations.length} violations`);
    await visit.close();
  }
}
await browser.close();
if (failures.length) {
  console.error(failures.join('\n'));
  process.exit(1);
}
