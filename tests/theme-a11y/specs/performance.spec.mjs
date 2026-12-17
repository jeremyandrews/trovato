// The performance budget (docs/design/themes.md, "Performance budget (part
// (f))"), on the front page and a post: the stylesheets of a first view at
// most 30 KB as gzip level 6, web fonts within the theme's budget, and
// cumulative layout shift at most 0.01, measured as served and again with
// every font request held 3 seconds. Then with the theme's first web font as
// heading and body, so the font checks see fonts load. Foglio's post with no
// images also stays under 25 KB as the design counts it: the HTML and the
// stylesheets gzipped, the kernel's scripts recorded beside them. A request
// that fails, or a response that errors or cannot be read, fails the page
// rather than count as small. (A fallback face's `local()` source may be
// missing on a runner; that is no transfer, so the fonts are judged by their
// requests, not by `document.fonts`.)
import { expect } from '@playwright/test';
import { gzipSync } from 'node:zlib';
import {
  defaultsLoadFonts, firstWebFont, fontBudget, item, open, pages, palettes, record, theme, url,
  test, useSettings,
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
  const failed = [];
  page.on('response', (response) => responses.push(response));
  page.on('requestfailed', (request) => failed.push(`${request.url()}: ${request.failure()?.errorText}`));
  await open(page, address, shows);
  await page.waitForLoadState('networkidle');
  await Promise.all(held);
  await page.evaluate(() => document.fonts.ready);
  // A shift is reported on the frame after it happens.
  await page.evaluate(() => new Promise((r) => requestAnimationFrame(() => setTimeout(r, 500))));
  const files = [];
  for (const response of responses) {
    // A redirect has no body; what it leads to is its own response.
    if (response.status() >= 300 && response.status() < 400) continue;
    if (!response.ok()) failed.push(`${response.url()}: ${response.status()}`);
    const body = await response.body().catch((e) => {
      failed.push(`${response.url()}: unreadable, ${e.message}`);
      return Buffer.alloc(0);
    });
    files.push({
      type: response.request().resourceType(),
      url: response.url(),
      raw: body.length,
      gzip: gzip(body),
    });
  }
  expect(failed, 'responses that failed or could not be read').toEqual([]);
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

// The theme's defaults, then (when it offers one) its first web font as
// heading and body, so the font checks see fonts load.
const configurations = [[{ palette: palettes[0] }, defaultsLoadFonts]];
if (firstWebFont) {
  configurations.push([
    { palette: palettes[0], font_heading: firstWebFont, font_body: firstWebFont },
    true,
  ]);
}
for (const [settings, fontsLoad] of configurations) {
  const fonts = settings.font_body ?? 'as the theme sets them';
  test.describe(`fonts ${fonts}`, () => {
    test.beforeAll(async () => {
      await useSettings(settings);
    });
    test.afterAll(async () => {
      await useSettings({ palette: palettes[0] });
    });

    for (const [name, address, shows] of measured) {
      test(`${name} is within budget`, async ({ page }) => {
        budget(`${name}, fonts ${fonts}`, await view(page, address, shows), fontsLoad);
      });

      test(`${name} does not shift while its fonts are held`, async ({ page }) => {
        const seen = await view(page, address, shows, { holdFonts: true });
        expect(seen.held > 0, 'font requests held').toBe(fontsLoad);
        budget(`${name}, fonts ${fonts}, held 3 s`, seen, fontsLoad);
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
