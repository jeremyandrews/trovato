// B626: the section menu over the coast path guide, the garden note and the
// harbour walk (scripts/seed-b626.sh). Not part of `npm test`, which runs
// specs/b626.spec.mjs; run by hand against a site seeded with
// scripts/seed-site.sh, signed in once (.auth/admin.json, as `npm test`
// leaves it):
//
//   ADMIN_A11Y_BASE=http://localhost:3199 node b626-screenshots.mjs
//
// It turns the sticky bar on through the customise screen, takes the
// screenshots into docs/screenshots/b626/ as an anonymous visitor at 390 and
// 1440 pixels, light and dark, runs axe (WCAG 2.2 A and AA) on every state
// it shows, and turns the bar off again. Any violation fails the run.
import { chromium } from 'playwright';
import AxeBuilder from '@axe-core/playwright';
import { fileURLToPath } from 'node:url';
import fs from 'node:fs';

const BASE = process.env.ADMIN_A11Y_BASE || 'http://localhost:3199';
const OUT = process.env.B626_OUT || fileURLToPath(new URL('../../docs/screenshots/b626/', import.meta.url));
// B626_THEME=<machine name> takes the bar mid page shots, light and dark,
// under that theme instead (a built in theme with a dark scheme), putting the
// site back on the stock theme after.
const THEME = process.env.B626_THEME || 'stock';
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
  await page.goto(`${BASE}/admin/appearance/customise?theme=${THEME}`);
  const box = page.locator('#customise-sticky-bar');
  if ((await box.isChecked()) !== on) {
    await box.setChecked(on);
    await Promise.all([
      page.waitForURL(/said=saved/),
      page.locator('button[name="op"][value^="save"]').first().click(),
    ]);
  }
  await context.close();
}

/** Make `theme` the site's theme, through the appearance screen. */
async function useTheme(browser, theme) {
  if (theme === 'stock' && THEME === 'stock') return;
  const context = await browser.newContext({ storageState: '.auth/admin.json' });
  const page = await context.newPage();
  await page.goto(`${BASE}/admin/appearance`);
  const use = page.locator(`form[action="/admin/appearance/use"]:has(input[value="${theme}"]) button`);
  if (await use.count()) await Promise.all([page.waitForLoadState('load'), use.click()]);
  await context.close();
}

/** Scroll the heading `id` just under the bar, as reading it would. */
async function readAt(page, id) {
  await page.evaluate((id) => {
    const heading = document.getElementById(id);
    window.scrollBy({ top: heading.getBoundingClientRect().top - 120, behavior: 'instant' });
  }, id);
  await page.waitForSelector('[data-sticky-bar]:not([hidden])');
  await page.evaluate((id) => {
    const bottom = document.querySelector('[data-sticky-bar] .sticky-bar__inner').getBoundingClientRect().bottom;
    const heading = document.getElementById(id);
    window.scrollBy({ top: heading.getBoundingClientRect().top - bottom - 4, behavior: 'instant' });
  }, id);
  await page.waitForTimeout(300);
}

const browser = await chromium.launch();
await useTheme(browser, THEME);
await stickyBar(browser, true);
try {
  // The stock theme has no dark scheme of its own: its shots are light.
  for (const scheme of THEME === 'stock' ? ['light'] : ['light', 'dark']) {
    for (const width of [390, 1440]) {
      const context = await browser.newContext({
        viewport: { width, height: width < 768 ? 844 : 900 },
        colorScheme: scheme,
      });
      const page = await context.newPage();
      await page.goto(`${BASE}/b626/coast-path`, { waitUntil: 'networkidle' });

      // Mid page, reading the fourth section, its heading just under the bar.
      await readAt(page, 'tides-and-timing');
      const name = THEME === 'stock' ? '' : `${THEME}-`;
      await page.screenshot({ path: `${OUT}${name}bar-mid-page-${width}-${scheme}.png` });
      await axe(page, `${THEME} bar mid page ${width} ${scheme}`);
      if (THEME !== 'stock') {
        await context.close();
        continue;
      }

      if (scheme === 'light') {
        // A later section chosen in the bar: marked, and kept in view on the line.
        await page.locator('[data-sticky-bar] a[href="#wildlife"]').click();
        await page.waitForTimeout(1200);
        await page.screenshot({ path: `${OUT}bar-later-section-${width}.png` });
        await axe(page, `bar later section ${width}`);
      }

      if (width === 1440 && scheme === 'light') {
        await page.evaluate(() => window.scrollTo({ top: 0, behavior: 'instant' }));
        await page.waitForTimeout(300);
        await page.screenshot({ path: `${OUT}guide-full-page-1440.png`, fullPage: true });
        await axe(page, 'guide full page 1440');
      }
      await context.close();
    }
  }

  // The menu placed in the page: the garden note's, in Content top, two
  // levels.
  if (THEME === 'stock') for (const width of [390, 1440]) {
    const context = await browser.newContext({ viewport: { width, height: width < 768 ? 844 : 900 } });
    const page = await context.newPage();
    await page.goto(`${BASE}/b626/garden`, { waitUntil: 'networkidle' });
    await page.screenshot({ path: `${OUT}menu-in-the-page-${width}.png` });
    await axe(page, `menu in the page ${width}`);
    await context.close();
  }

  // Without script: the harbour walk's menu, placed in the bar alone, is
  // drawn in the page under the header, a plain list of links. Axe needs
  // script, so this one state is looked at, not checked.
  if (THEME === 'stock') {
    const context = await browser.newContext({ viewport: { width: 390, height: 844 }, javaScriptEnabled: false });
    const page = await context.newPage();
    await page.goto(`${BASE}/b626/harbour`, { waitUntil: 'networkidle' });
    await page.screenshot({ path: `${OUT}bar-menu-without-script-390.png` });
    await context.close();
  }
} finally {
  await stickyBar(browser, false);
  await useTheme(browser, 'stock');
  await browser.close();
}

if (failures.length) {
  console.error(failures.join('\n'));
  process.exit(1);
}
console.log(`screenshots in ${OUT}`);
