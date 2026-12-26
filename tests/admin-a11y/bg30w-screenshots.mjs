// BG30w: a menu open over a map, with real tiles, in WebKit. Not part of
// `npm test`, which runs specs/bg30w.spec.mjs with the tile server answered by
// the test; run by hand against a site seeded with scripts/seed-site.sh, on a
// machine that reaches tile.openstreetmap.org, after a run of the specs, which
// leaves the signed in session the sticky bar is turned on with:
//
//   ADMIN_A11Y_BASE=http://localhost:3199 node bg30w-screenshots.mjs [before]
//
// It writes docs/screenshots/bg30w/ as an anonymous visitor. With `before`, on
// a checkout without the fix, it writes only the menu's picture. A tile that
// did not load fails the run.
import { webkit } from '@playwright/test';
import { fileURLToPath } from 'node:url';
import fs from 'node:fs';
import { setStickyBar } from './specs/sticky-bar-setting.mjs';

const BASE = process.env.ADMIN_A11Y_BASE || 'http://localhost:3199';
const OUT = fileURLToPath(new URL('../../docs/screenshots/bg30w/', import.meta.url));
const before = process.argv[2] === 'before';
const info = { project: { use: { baseURL: BASE } } };
fs.mkdirSync(OUT, { recursive: true });

const failures = [];
const browser = await webkit.launch();

/** The page with its map drawn, every tile loaded. */
async function visit(width) {
  const context = await browser.newContext({ viewport: { width, height: width < 768 ? 844 : 900 } });
  const page = await context.newPage();
  await page.goto(`${BASE}/tpa/map`, { waitUntil: 'networkidle' });
  await page.locator('.map__canvas').scrollIntoViewIfNeeded();
  await page.locator('.map__marker').first().waitFor();
  await page.waitForFunction(() => !document.querySelector('.leaflet-zoom-anim, .leaflet-pan-anim'));
  await page.waitForFunction(() => {
    const tiles = [...document.querySelectorAll('.leaflet-tile')];
    return tiles.length > 0 && tiles.every((t) => t.complete);
  });
  // Leaflet fades a tile in.
  await page.waitForTimeout(500);
  const missing = await page.locator('.leaflet-tile').evaluateAll((all) => all.filter((t) => !t.naturalWidth).length);
  if (missing) failures.push(`${width}: ${missing} tiles did not load`);
  return { context, page };
}

async function shot(page, name, options = {}) {
  await page.screenshot({ path: `${OUT}${name}.png`, ...options });
  console.log(`wrote ${name}.png`);
}

// A theme's header menu: a panel over the page with a small z-index, as the
// spec's (the stock theme's own opens in the flow and covers nothing).
{
  const { context, page } = await visit(390);
  await page.evaluate(() => {
    const map = document.querySelector('.map__canvas');
    map.scrollIntoView({ block: 'center', behavior: 'instant' });
    const box = map.getBoundingClientRect();
    const nav = document.createElement('nav');
    Object.assign(nav.style, { position: 'absolute', zIndex: '30', top: `${box.top + scrollY - 60}px`, left: `${box.left}px`, width: '15rem', padding: '0.5rem', background: '#fff', border: '1px solid #6b7280', boxShadow: '0 8px 24px rgb(0 0 0 / 0.2)' });
    for (const name of ['Homepage', 'The house', 'Photos', 'Amenities', 'Location', 'Around us', 'Reviews', 'Contact']) {
      const a = Object.assign(document.createElement('a'), { href: '#', textContent: name });
      Object.assign(a.style, { display: 'block', padding: '0.625rem', color: '#111827' });
      nav.append(a);
    }
    document.body.prepend(nav);
  });
  await shot(page, before ? 'menu-over-map-before-390' : 'menu-over-map-after-390');
  await context.close();
}

if (!before) {
  for (const width of [390, 1440]) {
    const { context, page } = await visit(width);
    await page.evaluate(() => window.scrollTo({ top: 0, behavior: 'instant' }));
    await shot(page, `full-page-${width}`, { fullPage: true });
    await context.close();
  }
  await setStickyBar(browser, info, true);
  try {
    const { context, page } = await visit(390);
    await page.evaluate(() => {
      document.body.style.paddingBottom = '1000px';
      const { top } = document.querySelector('.map__canvas').getBoundingClientRect();
      window.scrollBy({ top: top + 20, behavior: 'instant' });
    });
    await page.locator('.sticky-bar__menu').click();
    await page.locator('#sticky-bar-menu').waitFor();
    await shot(page, 'sticky-bar-menu-over-map-after-390');
    await context.close();
  } finally {
    await setStickyBar(browser, info, false);
  }
}
await browser.close();
if (failures.length) {
  console.error(failures.join('\n'));
  process.exit(1);
}
