// BG27eb: a site's bundled web fonts load from its own origin with
// `font-display: optional` and never shift the page
// (docs/design/themes.md, "Part (e), second half"). Not part of `npm test`;
// run by hand against a site whose default site draws with a fixture theme
// that has palettes, its body saved as Literata and its headings as Atkinson
// Hyperlegible Next, seeded with `trovato generate`:
//
//   BG27EB_POST=/item/<id> node bg27eb-fonts.mjs
//
// For the front page and the post, once normally and once with every font
// request delayed 3 seconds, it checks, and any failure fails the run:
//
//   (a) cumulative layout shift, read after document.fonts.ready and load
//       with input-caused shifts excluded, is at most 0.01;
//   (b) every @font-face in the page's sheets declares font-display: optional
//       (the metric matched fallback faces load no file and are exempt);
//   (c) no request goes to another host.
//
// BG27EB_SHOTS=<dir> also writes the post with the fonts loaded and with
// font requests blocked (the fallback), at 1440 and 390.
import { chromium } from 'playwright';

const BASE = process.env.ADMIN_A11Y_BASE || 'http://localhost:3227';
const POST = process.env.BG27EB_POST;
const SHOTS = process.env.BG27EB_SHOTS;
const MAX_SHIFT = 0.01;
const FAMILIES = ['Atkinson Hyperlegible Next', 'Literata'];

if (!POST) {
  console.error('BG27EB_POST=/item/<id> is required');
  process.exit(2);
}

const browser = await chromium.launch();
let failures = 0;

function check(ok, message) {
  console.log(`${ok ? 'ok  ' : 'FAIL'} ${message}`);
  if (!ok) failures += 1;
}

async function open(path, { font = 'normal', width = 1280 } = {}) {
  const context = await browser.newContext({ viewport: { width, height: 900 } });
  const page = await context.newPage();
  const hosts = new Set();
  const fonts = { seen: 0, failed: 0 };
  page.on('request', (request) => hosts.add(new URL(request.url()).host));
  page.on('response', (response) => {
    if (/\/static\/fonts\//.test(response.url()) && !response.ok()) fonts.failed += 1;
  });
  await page.route('**/static/fonts/**', async (route) => {
    fonts.seen += 1;
    if (font === 'blocked') return route.abort();
    if (font === 'delayed') await new Promise((done) => setTimeout(done, 3000));
    return route.continue();
  });
  await page.addInitScript(() => {
    window.shift = 0;
    new PerformanceObserver((list) => {
      for (const entry of list.getEntries()) {
        if (!entry.hadRecentInput) window.shift += entry.value;
      }
    }).observe({ type: 'layout-shift', buffered: true });
  });
  await page.goto(BASE + path, { waitUntil: 'load' });
  await page.evaluate(() => document.fonts.ready);
  return { context, page, hosts, fonts };
}

const optional = (page) =>
  page.evaluate(() => {
    const faces = [];
    const families = new Set();
    for (const sheet of document.styleSheets) {
      for (const rule of sheet.cssRules) {
        if (rule instanceof CSSFontFaceRule && /url\(/.test(rule.style.getPropertyValue('src'))) {
          faces.push(rule.style.getPropertyValue('font-display'));
          families.add(rule.style.getPropertyValue('font-family').replace(/["']/g, ''));
        }
      }
    }
    return { faces, families: [...families] };
  });

const paths = [['front page', '/'], ['post', POST]];
for (const [name, path] of paths) {
  for (const font of ['normal', 'delayed']) {
    const { context, page, hosts, fonts } = await open(path, { font });
    const shift = await page.evaluate(() => window.shift);
    check(shift <= MAX_SHIFT, `${name}, fonts ${font}: layout shift ${shift.toFixed(4)}`);
    const { faces, families } = await optional(page);
    check(
      faces.length > 0 && faces.every((d) => d === 'optional'),
      `${name}, fonts ${font}: ${faces.length} web faces, all font-display optional`,
    );
    check(
      FAMILIES.every((f) => families.includes(f)),
      `${name}, fonts ${font}: families ${families.join(', ')}`,
    );
    check(fonts.seen > 0, `${name}, fonts ${font}: ${fonts.seen} font requests reached the handler`);
    check(fonts.failed === 0, `${name}, fonts ${font}: ${fonts.failed} font responses failed`);
    const own = new URL(BASE).host;
    check([...hosts].every((h) => h === own), `${name}, fonts ${font}: hosts ${[...hosts].join(', ')}`);
    await context.close();
  }
}

if (SHOTS) {
  for (const width of [1440, 390]) {
    for (const font of ['normal', 'blocked']) {
      const { context, page } = await open(POST, { font, width });
      await page.screenshot({ path: `${SHOTS}/post-${width}-${font === 'normal' ? 'fonts' : 'fallback'}.png`, fullPage: true });
      await context.close();
    }
  }
}

await browser.close();
process.exit(failures ? 1 : 0);
