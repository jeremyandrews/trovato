// The performance budget (docs/design/themes.md, "Performance budget (part
// (f))"), on the front page and a post: the stylesheets of a first view at
// most 30 KB as gzip level 6, web fonts within the theme's budget, and
// cumulative layout shift at most 0.01, measured as served and again with
// every font request held 3 seconds. Then with the theme's first web font as
// heading and body, so the font checks see fonts load. Foglio's post with no
// images also stays under 25 KB, everything it loads gzipped.
import { test, expect } from '@playwright/test';
import { gzipSync } from 'node:zlib';
import {
  firstWebFont, fontBudget, item, open, pages, palettes, record, theme, url, useSettings,
} from './demo.mjs';

const measured = pages.filter(([name]) => ['front', 'thread'].includes(name));
const gzip = (body) => gzipSync(body, { level: 6 }).length;

// One first view of `address`: each response's type, URL and gzip size, and
// the layout shift once every font has arrived.
async function view(page, address, shows, { holdFonts = false } = {}) {
  await page.addInitScript(() => {
    window.layoutShift = 0;
    new PerformanceObserver((list) => {
      for (const entry of list.getEntries()) {
        if (!entry.hadRecentInput) window.layoutShift += entry.value;
      }
    }).observe({ type: 'layout-shift', buffered: true });
  });
  const held = [];
  if (holdFonts) {
    await page.route('**/*', (route) => {
      if (route.request().resourceType() !== 'font') return route.continue();
      const done = new Promise((r) => setTimeout(r, 3000)).then(() => route.continue());
      held.push(done);
      return done;
    });
  }
  const responses = [];
  page.on('response', (response) => responses.push(response));
  await open(page, address, shows);
  await page.waitForLoadState('networkidle');
  await Promise.all(held);
  await page.evaluate(() => document.fonts.ready);
  // A shift is reported on the frame after it happens.
  await page.evaluate(() => new Promise((r) => requestAnimationFrame(() => setTimeout(r, 500))));
  const files = [];
  for (const response of responses) {
    const body = await response.body().catch(() => Buffer.alloc(0));
    files.push({
      type: response.request().resourceType(),
      url: response.url(),
      raw: body.length,
      gzip: gzip(body),
    });
  }
  return { files, held: held.length, shift: await page.evaluate(() => window.layoutShift) };
}

function budget(name, { files, shift }, fontsLoad) {
  const sheets = files.filter((f) => f.type === 'stylesheet');
  const fonts = files.filter((f) => f.type === 'font');
  record('performance.jsonl', { page: name, sheets, fonts, shift });
  expect(sheets.length, 'stylesheets').toBeGreaterThan(0);
  expect(sheets.reduce((n, f) => n + f.gzip, 0), 'stylesheets, gzip').toBeLessThanOrEqual(30_000);
  expect(fonts.length > 0, 'web fonts load').toBe(fontsLoad);
  expect(fonts.reduce((n, f) => n + f.raw, 0), 'web fonts').toBeLessThanOrEqual(fontBudget);
  expect(shift, 'layout shift').toBeLessThanOrEqual(0.01);
}

for (const [settings, fontsLoad] of [
  [{ palette: palettes[0] }, theme !== 'foglio'],
  [{ palette: palettes[0], font_heading: firstWebFont, font_body: firstWebFont }, true],
]) {
  test.describe(`fonts ${settings.font_body ?? 'as the theme sets them'}`, () => {
    test.beforeAll(async () => {
      await useSettings(settings);
    });
    test.afterAll(async () => {
      await useSettings({ palette: palettes[0] });
    });

    for (const [name, address, shows] of measured) {
      test(`${name} is within budget`, async ({ page }) => {
        budget(name, await view(page, address, shows), fontsLoad);
      });

      test(`${name} does not shift while its fonts are held`, async ({ page }) => {
        const seen = await view(page, address, shows, { holdFonts: true });
        expect(seen.held > 0, 'font requests held').toBe(fontsLoad);
        budget(`${name} fonts held`, seen, fontsLoad);
      });
    }
  });
}

if (theme === 'foglio') test('a Foglio post with no images is under 25 KB', async ({ page }) => {
  await useSettings({ palette: palettes[0] });
  const { files } = await view(page, url('family', item('family', 'What the fig tree knows')), 'h1');
  expect(files.filter((f) => f.type === 'image'), 'images').toEqual([]);
  // The design's count: the HTML and the stylesheets. The kernel's scripts
  // are recorded beside it.
  const counted = files.filter((f) => ['document', 'stylesheet'].includes(f.type));
  const total = counted.reduce((n, f) => n + f.gzip, 0);
  record('performance.jsonl', { page: 'no images post', files, total });
  expect(counted.length, 'the page and its sheets').toBeGreaterThanOrEqual(4);
  expect(total, 'HTML and stylesheets, gzip').toBeLessThan(25_000);
});
