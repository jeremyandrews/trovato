// What the map checks share (b627.spec.mjs to b629.spec.mjs): a page opened with
// every request to another origin answered by the test, the tile server's
// included, and axe.
import { expect } from '@playwright/test';
import AxeBuilder from '@axe-core/playwright';
import zlib from 'node:zlib';

const TAGS = ['wcag2a', 'wcag2aa', 'wcag21a', 'wcag21aa', 'wcag22a', 'wcag22aa'];
// A tile's path on any server: /{z}/{x}/{y}, an extension or a suffix after.
const TILE_PATH = /\/(\d+)\/(\d+)\/(\d+)[^/]*$/;
const MAP_APPS = /^https:\/\/(maps\.apple\.com|www\.google\.com|www\.openstreetmap\.org)\//;

/** A 256 pixel square grey PNG: what the test's tile server answers. */
function tilePng() {
  const crc = (buf) => {
    let c = ~0;
    for (const byte of buf) {
      c ^= byte;
      for (let k = 0; k < 8; k++) c = (c >>> 1) ^ (0xedb88320 & -(c & 1));
    }
    return ~c >>> 0;
  };
  const chunk = (type, data) => {
    const head = Buffer.alloc(8);
    head.writeUInt32BE(data.length, 0);
    head.write(type, 4, 'ascii');
    const sum = Buffer.alloc(4);
    sum.writeUInt32BE(crc(Buffer.concat([Buffer.from(type, 'ascii'), data])), 0);
    return Buffer.concat([head, data, sum]);
  };
  const size = 256;
  const ihdr = Buffer.alloc(13);
  ihdr.writeUInt32BE(size, 0);
  ihdr.writeUInt32BE(size, 4);
  ihdr[8] = 8; // bit depth
  ihdr[9] = 0; // greyscale
  const rows = Buffer.alloc((size + 1) * size, 0xd8);
  for (let y = 0; y < size; y++) rows[y * (size + 1)] = 0;
  return Buffer.concat([
    Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]),
    chunk('IHDR', ihdr),
    chunk('IDAT', zlib.deflateSync(rows)),
    chunk('IEND', Buffer.alloc(0)),
  ]);
}
const TILE = tilePng();

export async function expectNoAxeViolations(page, label) {
  const results = await new AxeBuilder({ page }).withTags(TAGS).analyze();
  const found = results.violations.map((v) => `${v.id}: ${v.nodes.map((n) => n.target.join(' ')).join(', ')}`);
  expect(found, `${label}: axe violations`).toEqual([]);
}

/**
 * Open `path` at `width`. Every request to another origin is answered here
 * before it leaves the browser: a tile (any server's `/{z}/{x}/{y}` image)
 * is a grey square or refused (`tiles`: 'serve' or 'refuse') and recorded,
 * a maps app page is a stub, and anything else is refused and recorded in
 * `outside`. Nothing reaches a real tile server, whichever one the kernel
 * names.
 */
export async function open(browser, info, path, { width = 1440, tiles = 'serve', blockScripts = false, reducedMotion = 'no-preference', hasTouch = false, colorScheme = 'light' } = {}) {
  const origin = new URL(info.project.use.baseURL).origin;
  const context = await browser.newContext({
    baseURL: info.project.use.baseURL,
    storageState: '.auth/admin.json',
    viewport: { width, height: width < 768 ? 844 : 900 },
    reducedMotion,
    hasTouch,
    colorScheme,
  });
  const page = await context.newPage();
  const asked = [];
  const outside = [];
  const leaflet = [];
  await context.route((url) => url.origin !== origin, (route) => {
    const url = route.request().url();
    if (TILE_PATH.test(new URL(url).pathname)) {
      asked.push(url);
      return tiles === 'serve'
        ? route.fulfill({ status: 200, contentType: 'image/png', body: TILE })
        : route.abort('failed');
    }
    if (MAP_APPS.test(url)) {
      return route.fulfill({ status: 200, contentType: 'text/html', body: '<!doctype html><title>maps</title><p>maps</p>' });
    }
    outside.push(url);
    return route.abort('blockedbyclient');
  });
  if (blockScripts) await page.route(/\.m?js(\?|$)/, (route) => route.abort());
  page.on('request', (request) => {
    if (request.url().includes('/static/vendor/leaflet/leaflet.js')) leaflet.push(request.url());
  });
  const errors = [];
  page.on('pageerror', (e) => errors.push(e.message));
  const response = await page.goto(path, { waitUntil: 'networkidle' });
  expect(response.status(), path).toBe(200);
  return { context, page, asked, outside, leaflet, errors, response };
}

export const zooms = (asked) => asked.map((u) => Number(new URL(u).pathname.match(TILE_PATH)[1]));
