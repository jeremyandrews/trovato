// B547: the page wide lightbox, the `open_in_maps` look and the sticky bar
// over the holiday house (scripts/seed-b547.sh: 21 photos of three rooms,
// six places). Not part of `npm test`, which runs specs/b547.spec.mjs; run
// by hand against a site seeded with scripts/seed-site.sh, signed in once
// (.auth/admin.json, as `npm test` leaves it):
//
//   ADMIN_A11Y_BASE=http://localhost:3199 node b547-screenshots.mjs
//
// It turns the sticky bar on through the customise screen, takes the
// screenshots into docs/screenshots/b547/ as an anonymous visitor at 390
// and 1440 pixels, runs axe (WCAG 2.2 A and AA) on every state it shows,
// and turns the bar off again. Any violation fails the run.
import { chromium } from 'playwright';
import AxeBuilder from '@axe-core/playwright';
import { fileURLToPath } from 'node:url';
import fs from 'node:fs';

const BASE = process.env.ADMIN_A11Y_BASE || 'http://localhost:3199';
const OUT = process.env.B547_OUT || fileURLToPath(new URL('../../docs/screenshots/b547/', import.meta.url));
const TAGS = ['wcag2a', 'wcag2aa', 'wcag21a', 'wcag21aa', 'wcag22a', 'wcag22aa'];
fs.mkdirSync(OUT, { recursive: true });

const failures = [];

async function axe(page, label) {
  const results = await new AxeBuilder({ page }).withTags(TAGS).analyze();
  for (const v of results.violations) {
    failures.push(`${label}: ${v.id} (${v.nodes.length}) ${v.nodes.map((n) => n.target.join(' ')).join(', ')}`);
  }
  console.log(`axe ${label}: ${results.violations.length} violations`);
}

async function stickyBar(browser, on) {
  const context = await browser.newContext({ storageState: '.auth/admin.json' });
  const page = await context.newPage();
  await page.goto(`${BASE}/admin/appearance/customise?theme=stock`);
  await page.locator('#customise-sticky-bar').setChecked(on);
  // Wait for the save's redirect, or closing the page could cancel it.
  await Promise.all([
    page.waitForURL(/said=saved/),
    page.locator('button[name="op"][value^="save"]').first().click(),
  ]);
  await context.close();
}

const browser = await chromium.launch();
await stickyBar(browser, true);
try {
  for (const width of [390, 1440]) {
    const context = await browser.newContext({ viewport: { width, height: width < 768 ? 844 : 900 } });
    const page = await context.newPage();
    await page.goto(`${BASE}/gather/b547_house`, { waitUntil: 'networkidle' });

    if (width === 1440) {
      await page.screenshot({ path: `${OUT}house-full-page-1440.png`, fullPage: true });
      await axe(page, 'house page 1440');
    }

    // The lightbox, opened on the second Kitchen photo: group two.
    await page.locator('[data-lightbox-group="Kitchen"] a[data-lightbox-item]').nth(1).click();
    await page.waitForFunction(() => document.querySelector('.lightbox__counter')?.textContent === '9 of 21');
    await page.waitForTimeout(400);
    await page.screenshot({ path: `${OUT}lightbox-group-two-${width}.png` });
    await axe(page, `lightbox ${width}`);
    await page.keyboard.press('Escape');

    // The maps menu of the second place, open.
    const market = page.locator('details[data-behaviour="open_in_maps"]').nth(1);
    await market.scrollIntoViewIfNeeded();
    await market.locator('summary').click();
    await page.waitForTimeout(200);
    await market.evaluate((d) => d.scrollIntoView({ block: 'center' }));
    await page.screenshot({ path: `${OUT}maps-menu-open-${width}.png` });
    await axe(page, `maps menu ${width}`);
    await page.keyboard.press('Escape');

    // The sticky bar, mid page.
    await page.evaluate(() => window.scrollTo(0, document.documentElement.scrollHeight / 3));
    await page.waitForSelector('[data-sticky-bar]:not([hidden])');
    await page.waitForTimeout(200);
    await page.screenshot({ path: `${OUT}sticky-bar-mid-page-${width}.png` });
    await axe(page, `sticky bar ${width}`);
    await context.close();
  }
} finally {
  await stickyBar(browser, false);
  await browser.close();
}

if (failures.length) {
  console.error(failures.join('\n'));
  process.exit(1);
}
console.log(`screenshots in ${OUT}`);
