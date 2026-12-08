// B478e: gathers drawn through spreads. Not part of `npm test`; run by hand
// against a site holding fourteen photo stories (a `story` type with an image,
// a place and a date) and the gathers `stories_list`, `stories_grid`,
// `stories_table`, `stories_by_year` and `stories_more`, with the tile
// `latest_stories_grid` (a gather tile drawn as a two column grid) on the
// table's page:
//
//   ADMIN_A11Y_BASE=http://localhost:3478 node b478e-spreads.mjs
//
// It takes the screenshots into docs/screenshots/b478e/ and runs axe (WCAG
// 2.2 A and AA) on every page it shows; any violation fails the run.
import { chromium } from 'playwright';
import AxeBuilder from '@axe-core/playwright';
import { fileURLToPath } from 'node:url';

const BASE = process.env.ADMIN_A11Y_BASE || 'http://localhost:3478';
const OUT = process.env.B478E_OUT || fileURLToPath(new URL('../../docs/screenshots/b478e/', import.meta.url));
const TAGS = ['wcag2a', 'wcag2aa', 'wcag21a', 'wcag21aa', 'wcag22a', 'wcag22aa'];

const SHOTS = [
  { name: 'list-1440', path: '/gather/stories_list', width: 1440, wrapper: true },
  { name: 'grid-1440', path: '/gather/stories_grid', width: 1440, wrapper: true },
  { name: 'grid-390', path: '/gather/stories_grid', width: 390, wrapper: true },
  { name: 'table-1440', path: '/gather/stories_table', width: 1440, wrapper: true },
  { name: 'table-stacked-390', path: '/gather/stories_table', width: 390, wrapper: true },
  { name: 'grouped-by-year-1440', path: '/gather/stories_by_year', width: 1440, wrapper: true },
  { name: 'tile-grid-override-1440', path: '/gather/stories_table', width: 1440, tile: 'latest_stories_grid' },
  { name: 'full-page-grid-1440', path: '/gather/stories_grid', width: 1440, full: true },
];

const failures = [];

async function axe(page, label) {
  const results = await new AxeBuilder({ page }).withTags(TAGS).analyze();
  for (const v of results.violations) {
    failures.push(`${label}: ${v.id} (${v.nodes.length}) ${v.nodes.map((n) => n.target.join(' ')).join(', ')}`);
  }
  console.log(`axe ${label}: ${results.violations.length} violations`);
}

const browser = await chromium.launch();
try {
  for (const shot of SHOTS) {
    const context = await browser.newContext({ viewport: { width: shot.width, height: 900 } });
    const page = await context.newPage();
    const response = await page.goto(BASE + shot.path, { waitUntil: 'networkidle' });
    if (!response || response.status() !== 200) throw new Error(`${shot.path}: ${response && response.status()}`);
    await axe(page, shot.name);
    const file = `${OUT}${shot.name}.png`;
    if (shot.full) {
      await page.screenshot({ path: file, fullPage: true });
    } else if (shot.tile) {
      await page.locator(`#tile-${shot.tile}`).screenshot({ path: file });
    } else {
      await page.locator('.gather-query').first().screenshot({ path: file });
    }
    console.log(`wrote ${file}`);
    await context.close();
  }

  // Load more, after one click: the next page's rows join the grid, and
  // focus moves to the first of them.
  const context = await browser.newContext({ viewport: { width: 1440, height: 900 } });
  const page = await context.newPage();
  await page.goto(`${BASE}/gather/stories_more`, { waitUntil: 'networkidle' });
  const before = await page.locator('.spread-grid__cell').count();
  await page.locator('[data-behaviour="load_more"]').click();
  await page.waitForFunction((n) => document.querySelectorAll('.spread-grid__cell').length > n, before);
  const after = await page.locator('.spread-grid__cell').count();
  const lists = await page.locator('.spread__rows > ul').count();
  const focused = await page.evaluate(() => document.activeElement?.classList.contains('spread-grid__cell'));
  console.log(`load more: ${before} rows, then ${after}, in ${lists} list(s); focus on a new row: ${focused}`);
  if (after <= before || lists !== 1 || !focused) failures.push('load more did not continue the grid with focus on a new row');
  await axe(page, 'load-more-after-one-click');
  await page.locator('.gather-query').first().screenshot({ path: `${OUT}load-more-after-one-click-1440.png` });
  await context.close();
} finally {
  await browser.close();
}

if (failures.length) {
  console.error(failures.join('\n'));
  process.exit(1);
}
console.log('all pages pass axe');
