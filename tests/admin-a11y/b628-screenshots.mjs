// B628: lists with their maps, with real tiles and fifteen real places in two
// towns (scripts/seed-b628.sh). Not part of `npm test`, which runs
// specs/b628.spec.mjs with the tile server answered by the test; run by hand
// against a site seeded with scripts/seed-site.sh, signed in once by a
// Playwright run (.auth/admin.json), on a machine that reaches
// tile.openstreetmap.org:
//
//   ADMIN_A11Y_BASE=http://localhost:3199 node b628-screenshots.mjs
//
// It turns the sticky bar on while it runs, writes docs/screenshots/b628/ as
// an anonymous visitor and runs axe (WCAG 2.2 A and AA) on every state it
// shows. Any violation, or a tile that did not load, fails the run.
import { chromium } from '@playwright/test';
import AxeBuilder from '@axe-core/playwright';
import { fileURLToPath } from 'node:url';
import fs from 'node:fs';
import { setStickyBar } from './specs/sticky-bar-setting.mjs';

const BASE = process.env.ADMIN_A11Y_BASE || 'http://localhost:3199';
const OUT = process.env.B628_OUT || fileURLToPath(new URL('../../docs/screenshots/b628/', import.meta.url));
const TAGS = ['wcag2a', 'wcag2aa', 'wcag21a', 'wcag21aa', 'wcag22a', 'wcag22aa'];
const TOWNS = '/gather/b628_places';
fs.mkdirSync(OUT, { recursive: true });

const failures = [];
const browser = await chromium.launch();
const info = { project: { use: { baseURL: BASE } } };

async function settle(page) {
  await page.waitForFunction(() => !document.querySelector('.leaflet-zoom-anim, .leaflet-pan-anim'));
  await page.waitForFunction(() => [...document.querySelectorAll('.leaflet-tile')].every((t) => t.complete));
  await page.waitForTimeout(500);
  const missing = await page.locator('.leaflet-tile').evaluateAll((all) => all.filter((t) => !t.naturalWidth).length);
  if (missing) failures.push(`${page.url()}: ${missing} tiles did not load`);
}

async function open(path, width, { blockScripts = false } = {}) {
  const context = await browser.newContext({ viewport: { width, height: width < 768 ? 844 : 900 } });
  const page = await context.newPage();
  // The site's scripts refused, as a visitor without script sees it.
  if (blockScripts) await page.route(/\.m?js(\?|$)/, (route) => route.abort());
  await page.goto(`${BASE}${path}`, { waitUntil: 'networkidle' });
  if (!blockScripts) {
    for (const map of await page.locator('[data-map-list] [data-behaviour="map"]').all()) {
      await map.scrollIntoViewIfNeeded();
      await map.locator('.map__marker[aria-current="true"]').waitFor();
      await settle(page);
    }
    await page.evaluate(() => window.scrollTo({ top: 0, behavior: 'instant' }));
    await settle(page);
  }
  return { context, page };
}

async function shoot(page, name, target = page, options = {}) {
  // Before axe, which scrolls the page as it measures.
  await target.screenshot({ path: `${OUT}${name}.png`, ...options });
  const results = await new AxeBuilder({ page }).withTags(TAGS).analyze();
  for (const v of results.violations) {
    failures.push(`${name}: ${v.id} (${v.nodes.length}) ${v.nodes.map((n) => n.target.join(' ')).join(', ')}`);
  }
  console.log(`wrote ${name}.png, axe: ${results.violations.length} violations`);
}

const list = (page, n) => page.locator('[data-map-list]').nth(n);
const show = (page, n, number) => list(page, n).locator(`[data-number="${number}"] [data-map-show]`);

await setStickyBar(browser, info, true);
try {
  for (const width of [390, 1440]) {
    const { context, page } = await open(TOWNS, width);
    // Scrolled to first, as a visitor does: the sticky bar is then in place.
    await show(page, 0, 4).scrollIntoViewIfNeeded();
    await settle(page);
    await show(page, 0, 4).click();
    await settle(page);
    await shoot(page, `list-and-map-selected-${width}`);
    await context.close();
  }

  {
    const { context, page } = await open(TOWNS, 1440);
    await show(page, 0, 1).click();
    await settle(page);
    await shoot(page, 'two-close-pins', list(page, 0).locator('[data-behaviour="map"]'));
    await context.close();
  }

  {
    const { context, page } = await open(TOWNS, 1440);
    const box = await list(page, 0).boundingBox();
    await page.evaluate((top) => window.scrollTo({ top, behavior: 'instant' }), box.y + 300);
    await settle(page);
    await shoot(page, 'map-stuck-beside-scrolled-list');
    await context.close();
  }

  for (const width of [390, 1440]) {
    const { context, page } = await open(TOWNS, width, { blockScripts: true });
    await shoot(page, `no-script-${width}`);
    await context.close();
  }

  {
    const { context, page } = await open(TOWNS, 1440);
    await shoot(page, 'full-page-1440', page, { fullPage: true });
    await context.close();
  }

  {
    const { context, page } = await open('/tpa/map?cards', 1440);
    await show(page, 0, 3).click();
    await settle(page);
    await shoot(page, 'plugin-page-1440');
    await context.close();
  }
} finally {
  await setStickyBar(browser, info, false);
  await browser.close();
}
if (failures.length) {
  console.error(failures.join('\n'));
  process.exit(1);
}
