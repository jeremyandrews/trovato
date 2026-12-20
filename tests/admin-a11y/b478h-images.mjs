// B478h: image sets, measured and shown. Not part of `npm test`; run by hand
// against a site seeded with scripts/seed-stories.sh and scripts/seed-b478h.sh:
//
//   ADMIN_A11Y_BASE=http://localhost:3478 node b478h-images.mjs weight before
//   ADMIN_A11Y_BASE=http://localhost:3478 ADMIN_A11Y_USER=admin \
//     ADMIN_A11Y_PASSWORD=... node b478h-images.mjs after
//
// `weight <label>` loads the twelve card grid (/gather/stories_grid) at 1440
// and 390 pixels wide with an empty cache until the network is idle, and
// prints the bytes transferred, the images' share, the first image's address
// and bytes, and each card image's loading attributes. `after` does the same,
// then takes the screenshots into docs/screenshots/b478h/ and runs axe
// (WCAG 2.2 A and AA) on the grid and the image styles admin pages; any
// violation fails the run.
import { chromium } from 'playwright';
import AxeBuilder from '@axe-core/playwright';
import { fileURLToPath } from 'node:url';
import fs from 'node:fs';

const BASE = process.env.ADMIN_A11Y_BASE || 'http://localhost:3478';
const OUT = process.env.B478H_OUT || fileURLToPath(new URL('../../docs/screenshots/b478h/', import.meta.url));
const TAGS = ['wcag2a', 'wcag2aa', 'wcag21a', 'wcag21aa', 'wcag22a', 'wcag22aa'];
const [mode = 'after', label = mode] = process.argv.slice(2);
const GRID = `${BASE}/gather/stories_grid`;

const failures = [];

async function axe(page, name) {
  const results = await new AxeBuilder({ page }).withTags(TAGS).analyze();
  for (const v of results.violations) {
    failures.push(`${name}: ${v.id} (${v.nodes.length}) ${v.nodes.map((n) => n.target.join(' ')).join(', ')}`);
  }
  console.log(`axe ${name}: ${results.violations.length} violations`);
}

async function shoot(page, name, locator) {
  fs.mkdirSync(OUT, { recursive: true });
  const file = `${OUT}${name}.png`;
  if (locator) await page.locator(locator).first().screenshot({ path: file });
  else await page.screenshot({ path: file, fullPage: true });
  console.log(`wrote ${file}`);
}

/** The grid at `width` with an empty cache: bytes, images, the first image. */
async function weigh(browser, width) {
  const context = await browser.newContext({ viewport: { width, height: 900 } });
  const page = await context.newPage();
  const cdp = await context.newCDPSession(page);
  await cdp.send('Network.enable');
  await cdp.send('Network.setCacheDisabled', { cacheDisabled: true });
  const types = new Map();
  const urls = new Map();
  const bytes = new Map();
  cdp.on('Network.responseReceived', (e) => {
    types.set(e.requestId, e.type);
    urls.set(e.requestId, e.response.url);
  });
  cdp.on('Network.loadingFinished', (e) => bytes.set(e.requestId, e.encodedDataLength));
  await page.goto(GRID, { waitUntil: 'networkidle' });
  let total = 0;
  let images = 0;
  let imageCount = 0;
  const byUrl = new Map();
  for (const [id, n] of bytes) {
    total += n;
    byUrl.set(urls.get(id), n);
    if (types.get(id) === 'Image') {
      images += n;
      imageCount += 1;
    }
  }
  const cards = await page.$$eval('.spread-grid__cell img', (imgs) => imgs.map((img) => ({
    src: img.currentSrc || img.src,
    loading: img.getAttribute('loading'),
    fetchpriority: img.getAttribute('fetchpriority'),
    decoding: img.getAttribute('decoding'),
    width: img.getAttribute('width'),
    height: img.getAttribute('height'),
    sizes: img.getAttribute('sizes'),
  })));
  const first = cards[0];
  const firstBytes = first ? byUrl.get(new URL(first.src, BASE).href) : undefined;
  const html = await page.$$eval('.spread-grid__cell', (cells) => cells.slice(0, 2).map((c) => c.querySelector('figure, picture, img')?.outerHTML || ''));
  await context.close();
  return { width, total, images, imageCount, cards, first, firstBytes, html };
}

const browser = await chromium.launch();
try {
  const results = [];
  for (const width of [1440, 390]) {
    const r = await weigh(browser, width);
    results.push(r);
    console.log(`\n== ${label} ${width}px: ${r.total} bytes transferred, ${r.images} in ${r.imageCount} images`);
    console.log(`first image: ${r.first?.src} (${r.firstBytes} bytes)`);
    r.cards.forEach((c, i) => console.log(`card ${i + 1}: loading=${c.loading} fetchpriority=${c.fetchpriority} decoding=${c.decoding} width=${c.width} height=${c.height}`));
    console.log('first two cards:');
    r.html.forEach((h) => console.log(h));
  }
  fs.writeFileSync(`/tmp/b478h-weight-${label}.json`, JSON.stringify(results, null, 2));

  if (mode === 'after') {
    // The grid, as a visitor sees it.
    for (const width of [390, 1440]) {
      const context = await browser.newContext({ viewport: { width, height: 900 } });
      const page = await context.newPage();
      await page.goto(GRID, { waitUntil: 'networkidle' });
      // Every lazy image in, for the picture of the whole grid.
      await page.evaluate(async () => {
        for (let y = 0; y < document.body.scrollHeight; y += 400) {
          window.scrollTo(0, y);
          await new Promise((r) => setTimeout(r, 150));
        }
        window.scrollTo(0, 0);
      });
      await page.waitForLoadState('networkidle');
      await axe(page, `grid-${width}`);
      await shoot(page, `card-grid-${width}`, '.gather-query');
      if (width === 1440) await shoot(page, 'card-grid-page-1440');
      await context.close();
    }

    // The admin, signed in.
    const context = await browser.newContext({ viewport: { width: 1440, height: 1000 } });
    const page = await context.newPage();
    await page.goto(`${BASE}/user/login`);
    await page.fill('#username', process.env.ADMIN_A11Y_USER || 'admin');
    await page.fill('#password', process.env.ADMIN_A11Y_PASSWORD || '');
    await Promise.all([page.waitForURL((u) => !u.pathname.startsWith('/user/login')), page.click('form [type=submit]')]);
    for (const [name, path] of [
      ['image-styles-list', '/admin/config/image-styles'],
      ['image-style-edit', '/admin/config/image-styles/medium/edit'],
      ['image-set-edit', '/admin/config/image-styles/sets/card/edit'],
    ]) {
      const response = await page.goto(`${BASE}${path}`, { waitUntil: 'networkidle' });
      if (response.status() !== 200) throw new Error(`${path} answered ${response.status()}`);
      if (name === 'image-style-edit') {
        // Change the form: the live preview follows before anything is saved.
        await page.selectOption('#edit-effect_2_type, [name=effect_2_type]', 'desaturate');
        await page.waitForFunction(() => {
          const img = document.getElementById('image-style-live');
          return img && !img.hidden && img.complete && img.naturalWidth > 0 && img.src.includes('desaturate');
        });
      }
      await axe(page, name);
      await shoot(page, name);
    }
    await context.close();
  }
} finally {
  await browser.close();
}
if (failures.length) {
  console.error(`\naxe violations:\n${failures.join('\n')}`);
  process.exit(1);
}
