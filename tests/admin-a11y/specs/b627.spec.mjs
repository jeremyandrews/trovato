// B627: a movable map on OpenStreetMap tiles (docs/design/display.md,
// "Maps") in a browser, over what scripts/seed-b627.sh adds: the B547
// places' item pages drawn with the `map` look (one place each), and
// test_plugin_api's themed page /tpa/map, which writes the map markup for
// four numbered places, one named with markup and quotes.
//
// The tile server is answered here, never the real one: every tile is a
// small grey image, or refused, by the test. Each check runs at 390 and 1440
// pixels wide, in Chromium (the `light` project) and in WebKit (the
// `webkit` project, `npm run test:webkit`).
import { test, expect } from '@playwright/test';
import AxeBuilder from '@axe-core/playwright';
import zlib from 'node:zlib';

const TAGS = ['wcag2a', 'wcag2aa', 'wcag21a', 'wcag21aa', 'wcag22a', 'wcag22aa'];
const WIDTHS = [390, 1440];
const TILES = /^https:\/\/tile\.openstreetmap\.org\/(\d+)\/(\d+)\/(\d+)\.png$/;
const PLACE = '/item/b5470000-0000-4000-8000-000000000302';
const PLACE_NAME = 'Mercato & Duomo, San Gimignano';
const PLUGIN_PAGE = '/tpa/map';

test.beforeEach(async ({}, info) => {
  test.skip(!['light', 'webkit'].includes(info.project.name), 'checked in Chromium (light) and WebKit');
});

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

async function expectNoAxeViolations(page, label) {
  const results = await new AxeBuilder({ page }).withTags(TAGS).analyze();
  const found = results.violations.map((v) => `${v.id}: ${v.nodes.map((n) => n.target.join(' ')).join(', ')}`);
  expect(found, `${label}: axe violations`).toEqual([]);
}

/**
 * Open `path` at `width`, the tile server answered (`tiles`: 'serve' or
 * 'refuse') and every tile asked for recorded, the maps apps answered too.
 */
async function open(browser, info, path, { width = 1440, tiles = 'serve', blockScripts = false } = {}) {
  const context = await browser.newContext({
    baseURL: info.project.use.baseURL,
    storageState: '.auth/admin.json',
    viewport: { width, height: width < 768 ? 844 : 900 },
  });
  const page = await context.newPage();
  const asked = [];
  const outside = [];
  await context.route(TILES, (route) => {
    asked.push(route.request().url());
    return tiles === 'serve'
      ? route.fulfill({ status: 200, contentType: 'image/png', body: TILE })
      : route.abort('failed');
  });
  await context.route(/^https:\/\/(maps\.apple\.com|www\.google\.com|www\.openstreetmap\.org)\//, (route) =>
    route.fulfill({ status: 200, contentType: 'text/html', body: '<!doctype html><title>maps</title><p>maps</p>' }),
  );
  if (blockScripts) await page.route(/\.m?js(\?|$)/, (route) => route.abort());
  page.on('request', (request) => {
    const url = new URL(request.url());
    if (url.origin !== new URL(info.project.use.baseURL).origin && !TILES.test(request.url())) outside.push(request.url());
  });
  const errors = [];
  page.on('pageerror', (e) => errors.push(e.message));
  const response = await page.goto(path, { waitUntil: 'networkidle' });
  expect(response.status(), path).toBe(200);
  return { context, page, asked, outside, errors, response };
}

const zooms = (asked) => asked.map((u) => Number(u.match(TILES)[1]));

for (const width of WIDTHS) {
  test.describe(`at ${width} pixels`, () => {
    test('one place through the look: a map at street level with its marker and attribution', async ({ browser }, info) => {
      const { context, page, asked, outside, errors, response } = await open(browser, info, PLACE, { width });
      expect(response.headers()['content-security-policy']).toContain("img-src 'self' data: https://tile.openstreetmap.org;");
      const map = page.locator('[data-behaviour="map"]');
      await expect(map).toHaveClass(/map--drawn/);
      await expect(map.locator('.leaflet-container')).toBeVisible();
      await expect(map.locator('.map__places')).toBeHidden();
      const markers = map.getByRole('button', { name: PLACE_NAME });
      await expect(markers).toHaveCount(1);
      await expect(map.locator('.leaflet-control-attribution')).toBeVisible();
      await expect(map.locator('.leaflet-control-attribution a')).toHaveText('© OpenStreetMap contributors');
      await expect(map.locator('.leaflet-control-attribution a')).toHaveAttribute('href', 'https://www.openstreetmap.org/copyright');
      await expect(map.getByRole('button', { name: 'Zoom in' })).toBeVisible();
      // One place opens at the look's zoom, 16.
      await expect.poll(() => asked.length).toBeGreaterThan(0);
      expect(new Set(zooms(asked))).toEqual(new Set([16]));
      // The attribution lies inside the map.
      const box = await map.locator('.leaflet-container').boundingBox();
      const credit = await map.locator('.leaflet-control-attribution').boundingBox();
      expect(credit.x).toBeGreaterThanOrEqual(box.x - 1);
      expect(credit.x + credit.width).toBeLessThanOrEqual(box.x + box.width + 1);
      expect(outside, 'nothing but tiles from another origin').toEqual([]);
      expect(errors).toEqual([]);
      await expectNoAxeViolations(page, `the look at ${width}`);
      await context.close();
    });

    test('a plugin page of four places: markers, a popup holding the maps menu, links that navigate', async ({ browser }, info) => {
      const { context, page, errors } = await open(browser, info, PLUGIN_PAGE, { width });
      const map = page.locator('[data-behaviour="map"]');
      await expect(map).toHaveClass(/map--drawn/);
      const markers = map.locator('.map__marker');
      await expect(markers).toHaveCount(4);
      // Each marker is a button named for its place, the name escaped as text.
      await expect(map.getByRole('button', { name: '1 Mercato & Duomo, San Gimignano' })).toBeVisible();
      await expect(map.getByRole('button', { name: '2 Torre "Grossa" <b>viewpoint</b>' })).toBeAttached();
      expect(await page.locator('b', { hasText: 'viewpoint' }).count()).toBe(0);
      // All four places are in view.
      const box = await map.locator('.leaflet-container').boundingBox();
      for (let i = 0; i < 4; i++) {
        const m = await markers.nth(i).boundingBox();
        expect(m.x + m.width / 2).toBeGreaterThan(box.x);
        expect(m.x + m.width / 2).toBeLessThan(box.x + box.width);
        expect(m.y + m.height / 2).toBeGreaterThan(box.y);
        expect(m.y + m.height / 2).toBeLessThan(box.y + box.height);
      }
      await map.getByRole('button', { name: '3 Monteriggioni' }).click();
      const popup = map.locator('.leaflet-popup');
      await expect(popup).toBeVisible();
      await expect(popup.locator('details[data-behaviour="open_in_maps"]')).toHaveAttribute('open', '');
      const google = popup.locator('a.look-maps__link--google');
      await expect(google).toHaveAttribute('href', 'https://www.google.com/maps/dir/?api=1&destination=43.3896,11.2235&travelmode=driving');
      await expect(popup.locator('a.look-maps__link--apple')).toHaveAttribute('href', 'https://maps.apple.com/directions?destination=43.3896,11.2235&mode=driving');
      await expect(map.getByRole('button', { name: '3 Monteriggioni' })).toHaveAttribute('aria-expanded', 'true');
      await expectNoAxeViolations(page, `the popup at ${width}`);
      // A click on a link in the popup navigates: Leaflet does not take it.
      await Promise.all([page.waitForURL(/^https:\/\/www\.google\.com\/maps\/dir\//), google.click()]);
      expect(errors).toEqual([]);
      await context.close();
    });

    test('the keyboard opens a marker, Escape returns to it, and the map pans and zooms', async ({ browser }, info) => {
      const { context, page, asked } = await open(browser, info, PLUGIN_PAGE, { width });
      const map = page.locator('[data-behaviour="map"]');
      await expect(map).toHaveClass(/map--drawn/);
      const marker = map.getByRole('button', { name: '4 Volterra' });
      await marker.focus();
      await page.keyboard.press('Enter');
      const popup = map.locator('.leaflet-popup');
      await expect(popup).toBeVisible();
      // Opened from the keyboard, the popup takes focus on its first link.
      await expect(popup.locator('a.look-maps__link--apple')).toBeFocused();
      await page.keyboard.press('Escape');
      await expect(popup).toHaveCount(0);
      await expect(marker).toBeFocused();
      await expect(marker).toHaveAttribute('aria-expanded', 'false');

      // The map itself takes focus, then + zooms in and an arrow pans.
      const canvas = map.locator('.leaflet-container');
      await canvas.focus();
      await expect(canvas).toBeFocused();
      const before = Math.max(...zooms(asked));
      await page.keyboard.press('+');
      await expect.poll(() => Math.max(...zooms(asked))).toBe(before + 1);
      const pane = map.locator('.leaflet-map-pane');
      const start = await pane.getAttribute('style');
      await page.keyboard.press('ArrowRight');
      await expect.poll(() => pane.getAttribute('style')).not.toBe(start);
      await context.close();
    });

    test('the mouse wheel scrolls the page and does not zoom', async ({ browser }, info) => {
      const { context, page, asked } = await open(browser, info, PLACE, { width });
      const map = page.locator('[data-behaviour="map"]');
      await expect(map).toHaveClass(/map--drawn/);
      const box = await map.locator('.leaflet-container').boundingBox();
      await page.mouse.move(box.x + box.width / 2, box.y + box.height / 2);
      const scrolled = await page.evaluate(() => window.scrollY);
      await page.mouse.wheel(0, 300);
      await expect.poll(() => page.evaluate(() => window.scrollY)).toBeGreaterThan(scrolled);
      expect(new Set(zooms(asked))).toEqual(new Set([16]));
      await context.close();
    });

    test('without script: each place and its links, and the links navigate', async ({ browser }, info) => {
      const { context, page, asked } = await open(browser, info, PLUGIN_PAGE, { width, blockScripts: true });
      const map = page.locator('[data-behaviour="map"]');
      await expect(map.locator('.leaflet-container')).toHaveCount(0);
      const names = map.locator('.map__place .map__name');
      await expect(names).toHaveText([
        'Mercato & Duomo, San Gimignano',
        'Torre "Grossa" <b>viewpoint</b>',
        'Monteriggioni',
        'Volterra',
      ]);
      const volterra = map.locator('.map__place').nth(3);
      await volterra.locator('summary').click();
      await expect(volterra.locator('details')).toHaveAttribute('open', '');
      await expectNoAxeViolations(page, `no script at ${width}`);
      await Promise.all([
        page.waitForURL(/^https:\/\/maps\.apple\.com\/directions\?/),
        volterra.locator('a.look-maps__link--apple').click(),
      ]);
      expect(asked).toEqual([]);
      await context.close();
    });

    test('tiles refused: the map says so, and its markers and links still work', async ({ browser }, info) => {
      const { context, page } = await open(browser, info, PLUGIN_PAGE, { width, tiles: 'refuse' });
      const map = page.locator('[data-behaviour="map"]');
      await expect(map).toHaveClass(/map--drawn/);
      await expect(map.locator('.map__note')).toHaveText("The map's background could not be loaded. The places and their links still work.");
      await expect(map.locator('.leaflet-control-attribution')).toBeVisible();
      // The map as it stands with no tiles; an open popup is checked above.
      await expectNoAxeViolations(page, `tiles refused at ${width}`);
      await map.getByRole('button', { name: '1 Mercato & Duomo, San Gimignano' }).click();
      const popup = map.locator('.leaflet-popup');
      await expect(popup).toBeVisible();
      await Promise.all([
        page.waitForURL(/^https:\/\/maps\.apple\.com\/directions\?/),
        popup.locator('a.look-maps__link--apple').click(),
      ]);
      await context.close();
    });
  });
}

test('a page without a map loads no map, script or tile', async ({ browser }, info) => {
  const { context, page, asked, response } = await open(browser, info, '/tpa/themed');
  expect(response.headers()['content-security-policy']).not.toContain('tile.openstreetmap.org');
  expect(await page.locator('script[src*="behaviours/map.js"], link[href*="leaflet"]').count()).toBe(0);
  expect(asked).toEqual([]);
  await context.close();
});
