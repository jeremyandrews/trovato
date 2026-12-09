// B478f: the interactive spreads drawn over the photo stories
// (scripts/seed-stories.sh). Not part of `npm test`, which runs
// specs/spreads.spec.mjs; run by hand against a site seeded with
// scripts/seed-site.sh (which adds the stories):
//
//   ADMIN_A11Y_BASE=http://localhost:3478 node b478f-spreads.mjs
//
// It takes the screenshots into docs/screenshots/b478f/ as an anonymous
// visitor and runs axe (WCAG 2.2 A and AA) on every page it shows, with the
// lightbox open as well; any violation fails the run.
import { chromium } from 'playwright';
import AxeBuilder from '@axe-core/playwright';
import { fileURLToPath } from 'node:url';
import fs from 'node:fs';

const BASE = process.env.ADMIN_A11Y_BASE || 'http://localhost:3478';
const OUT = process.env.B478F_OUT || fileURLToPath(new URL('../../docs/screenshots/b478f/', import.meta.url));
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

/** Wait until the carousel rests with real slide `n` first in view. */
async function restsOn(page, n) {
  await page.waitForFunction((want) => {
    const track = document.querySelector('.spread-carousel__track');
    const edge = track.getBoundingClientRect().left;
    const first = [...track.children].find((s) => !s.hidden && Math.abs(s.getBoundingClientRect().left - edge) < 2);
    return first && !first.dataset.clone && first.id.endsWith(`-slide-${want}`);
  }, n);
  await page.waitForTimeout(300);
}

async function shoot(page, name, locator) {
  const file = `${OUT}${name}.png`;
  if (locator) await page.locator(locator).first().screenshot({ path: file });
  else await page.screenshot({ path: file, fullPage: true });
  console.log(`wrote ${file}`);
}

const browser = await chromium.launch();
try {
  for (const width of [390, 1440]) {
    const context = await browser.newContext({ viewport: { width, height: 900 }, hasTouch: width < 500 });
    const page = await context.newPage();
    await page.goto(`${BASE}/gather/stories_carousel`, { waitUntil: 'networkidle' });
    await axe(page, `carousel-${width}`);
    await shoot(page, `carousel-${width}-slide-1`, '.gather-query');
    // Back from the first slide: the loop lands on the last.
    await page.locator('.spread-carousel__previous').click();
    await restsOn(page, 14);
    await page.locator('.spread-carousel__previous').focus();
    await axe(page, `carousel-${width}-last`);
    await shoot(page, `carousel-${width}-last-after-wrap`, '.gather-query');
    if (width === 1440) await shoot(page, 'full-page-carousel-1440');
    await context.close();
  }

  {
    // Script blocked: the row a visitor scrolls.
    const context = await browser.newContext({ viewport: { width: 390, height: 900 } });
    const page = await context.newPage();
    await page.route(/\.m?js(\?|$)/, (route) => route.abort());
    await page.goto(`${BASE}/gather/stories_carousel`, { waitUntil: 'networkidle' });
    await page.locator('.spread-carousel__track').evaluate((t) => t.scrollBy({ left: t.clientWidth * 0.6, behavior: 'instant' }));
    await axe(page, 'carousel-no-script-390');
    await shoot(page, 'carousel-no-script-390', '.gather-query');
    await context.close();
  }

  {
    const context = await browser.newContext({ viewport: { width: 1440, height: 900 } });
    const page = await context.newPage();
    await page.goto(`${BASE}/gather/stories_gallery`, { waitUntil: 'networkidle' });
    await axe(page, 'gallery-grid-1440');
    await shoot(page, 'gallery-grid-1440', '.gather-query');
    await page.locator('a[data-lightbox-item]').nth(4).click();
    await page.waitForSelector('dialog.lightbox[open]');
    await page.waitForFunction(() => document.querySelector('.lightbox__image').complete);
    await axe(page, 'gallery-lightbox-1440');
    await page.screenshot({ path: `${OUT}gallery-lightbox-1440.png` });
    console.log(`wrote ${OUT}gallery-lightbox-1440.png`);
    await context.close();
  }

  {
    const context = await browser.newContext({ viewport: { width: 1440, height: 900 } });
    const page = await context.newPage();
    await page.goto(`${BASE}/gather/stories_accordion`, { waitUntil: 'networkidle' });
    await page.locator('.spread-accordion__toggle').nth(2).click();
    await axe(page, 'accordion-1440');
    await shoot(page, 'accordion-one-open-1440', '.gather-query');
    await context.close();
  }

  for (const width of [1440, 390]) {
    const context = await browser.newContext({ viewport: { width, height: 900 } });
    const page = await context.newPage();
    await page.goto(`${BASE}/gather/stories_tabs`, { waitUntil: 'networkidle' });
    await axe(page, `tabs-${width}`);
    await shoot(page, width === 1440 ? 'tabs-1440' : 'tabs-as-accordion-390', '.gather-query');
    await context.close();
  }
} finally {
  await browser.close();
}

if (failures.length) {
  console.error(failures.join('\n'));
  process.exit(1);
}
