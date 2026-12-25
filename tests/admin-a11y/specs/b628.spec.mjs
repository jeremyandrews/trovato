// B628: a list with its map (docs/design/display.md, "A list with its map")
// in a browser, over what scripts/seed-b628.sh adds: fifteen places in two
// towns drawn through the `map` spread, and test_plugin_api's page
// /tpa/map?cards, which ties cards of its own to a map. The tile server is
// answered by the test (map-helpers.mjs). Checked at 390 and 1440 pixels
// wide, in Chromium (the `light` project) and WebKit (`npm run test:webkit`).
import { test, expect } from '@playwright/test';
import { expectNoAxeViolations, open } from './map-helpers.mjs';

const WIDTHS = [390, 1440];
const TOWNS = '/gather/b628_places';

test.beforeEach(async ({}, info) => {
  test.skip(!['light', 'webkit'].includes(info.project.name), 'checked in Chromium (light) and WebKit');
});

/** The nth list of the page with its map, drawn. */
async function drawn(page, n = 0) {
  const list = page.locator('[data-map-list]').nth(n);
  await list.locator('[data-behaviour="map"]').scrollIntoViewIfNeeded();
  await expect(list.locator('.map__marker[aria-current="true"]')).toHaveCount(1);
  return list;
}

const card = (list, number) => list.locator(`[data-map-card][data-number="${number}"]`);
const pin = (list, number) =>
  list.locator('.map__marker').filter({ has: list.page().locator('.map__marker-number', { hasText: new RegExp(`^${number}$`) }) });
const centre = async (locator) => {
  const b = await locator.boundingBox();
  return { x: b.x + b.width / 2, y: b.y + b.height / 2 };
};

/** One card, its pin and no other are selected, and the line names it. */
async function expectSelected(list, number, name) {
  await expect(list.locator('[data-map-card][aria-current="true"]')).toHaveCount(1);
  await expect(card(list, number)).toHaveAttribute('aria-current', 'true');
  await expect(list.locator('.map__marker[aria-current="true"]')).toHaveCount(1);
  await expect(pin(list, number)).toHaveAttribute('aria-current', 'true');
  await expect(list.locator('.map__selected')).toHaveText(`Selected: ${number}. ${name}`);
}

/** The map's pins, once it has stopped moving, clear of each other. */
async function expectPinsApart(list) {
  const boxes = await list.locator('.map__marker').evaluateAll((all) =>
    all.map((m) => {
      const b = m.getBoundingClientRect();
      return { x: b.x + b.width / 2, y: b.y + b.height / 2, w: b.width };
    }),
  );
  for (let i = 0; i < boxes.length; i += 1) {
    expect(boxes[i].w).toBeGreaterThanOrEqual(24);
    for (let j = i + 1; j < boxes.length; j += 1) {
      const apart = Math.hypot(boxes[i].x - boxes[j].x, boxes[i].y - boxes[j].y);
      expect(apart, `pins ${i} and ${j}`).toBeGreaterThanOrEqual((boxes[i].w + boxes[j].w) / 2);
    }
  }
}

/** The selected pin lies at the centre of the map, where "Show on map" put it. */
async function expectCentred(list, number) {
  await expect
    .poll(async () => {
      const [a, b] = [await centre(pin(list, number)), await centre(list.locator('.map__canvas'))];
      return Math.max(Math.abs(a.x - b.x), Math.abs(a.y - b.y));
    })
    .toBeLessThanOrEqual(2);
}

for (const width of WIDTHS) {
  test.describe(`at ${width} pixels`, () => {
    test('each town has its list and map, numbers agree, and the first place is selected', async ({ browser }, info) => {
      const { context, page, errors, outside } = await open(browser, info, TOWNS, { width });
      await expect(page.locator('[data-map-list]')).toHaveCount(2);
      for (const [n, town, places, first] of [
        [0, 'San Gimignano', 7, 'Piazza della Cisterna'],
        [1, 'Siena', 7, 'Piazza del Campo'],
      ]) {
        const list = await drawn(page, n);
        await expect(list.getByRole('region', { name: `Map: ${town}` })).toBeVisible();
        await expect(list.locator('.map__marker')).toHaveCount(places);
        for (let i = 1; i <= places; i += 1) {
          await expect(card(list, i).locator('[data-row-number]')).toHaveText(String(i));
          const name = await card(list, i).getAttribute('data-name');
          await expect(pin(list, i).locator('.visually-hidden')).toHaveText(name);
        }
        await expectSelected(list, 1, first);
      }
      // The walk has no place: its card and number stay, with nothing to show.
      const walk = card(page.locator('[data-map-list]').first(), 8);
      await expect(walk).toContainText('A walk along the old walls');
      await expect(walk.locator('[data-map-show], details')).toHaveCount(0);
      expect(errors).toEqual([]);
      expect(outside).toEqual([]);
      await expectNoAxeViolations(page, `two towns at ${width}`);
      await context.close();
    });

    test('"Show on map" selects and centres the pin and brings the map into view', async ({ browser }, info) => {
      const { context, page } = await open(browser, info, TOWNS, { width });
      const list = await drawn(page);
      await expect(list.locator('.map__selected')).toHaveAttribute('role', 'status');
      await card(list, 6).getByRole('button', { name: "Show on map: Chiesa di Sant'Agostino" }).click();
      await expectSelected(list, 6, "Chiesa di Sant'Agostino");
      await expectCentred(list, 6);
      await expect(list.locator('.map__canvas')).toBeInViewport({ ratio: 0.99 });
      // The other town's selection is its own.
      await expectSelected(await drawn(page, 1), 1, 'Piazza del Campo');
      await expectNoAxeViolations(page, `a place selected at ${width}`);
      await context.close();
    });

    test('choosing a pin selects its card and scrolls it into view, by pointer and keyboard', async ({ browser }, info) => {
      const { context, page } = await open(browser, info, TOWNS, { width });
      const list = await drawn(page);
      await pin(list, 7).click();
      await expectSelected(list, 7, 'Porta San Giovanni');
      await expect(card(list, 7)).toBeInViewport({ ratio: 0.99 });
      await pin(list, 5).focus();
      await page.keyboard.press('Enter');
      await expectSelected(list, 5, 'Rocca di Montestaffoli');
      await expect(card(list, 5)).toBeInViewport({ ratio: 0.99 });
      await expect(list.locator('.leaflet-popup')).toHaveCount(0);
      await context.close();
    });

    test('two places 20 metres apart are both tappable, and the selected pin keeps its place', async ({ browser }, info) => {
      const { context, page } = await open(browser, info, TOWNS, { width, reducedMotion: 'reduce' });
      const list = await drawn(page);
      await expectPinsApart(list);
      await pin(list, 2).click();
      await expectSelected(list, 2, 'Gelateria Dondoli');
      await expectPinsApart(list);
      await list.locator('.map__canvas').scrollIntoViewIfNeeded();
      await pin(list, 1).click();
      await expectSelected(list, 1, 'Piazza della Cisterna');
      await expectPinsApart(list);
      // Centred, a zoom about the centre leaves its true place there: the
      // pin must be there too, at each zoom, with its neighbour clear of it.
      await card(list, 2).locator('[data-map-show]').click();
      await expectCentred(list, 2);
      for (const button of ['Zoom out', 'Zoom out', 'Zoom in', 'Zoom in', 'Zoom in']) {
        await list.getByRole('button', { name: button }).click();
        await expectCentred(list, 2);
        await expectPinsApart(list);
      }
      await context.close();
    });

    test('load more: rows join their town\'s list and map, numbered on', async ({ browser }, info) => {
      const { context, page, errors } = await open(browser, info, '/gather/b628_more', { width });
      const list = await drawn(page);
      await expect(list.locator('.map__marker')).toHaveCount(5);
      await page.getByRole('link', { name: 'Load more' }).click();
      await expect(list.locator('[data-map-card]')).toHaveCount(8);
      await expect(page.locator('[data-map-list]')).toHaveCount(2);
      await expect(list.locator('[data-row-number]')).toHaveText(['1', '2', '3', '4', '5', '6', '7', '8']);
      await expect(list.locator('.map__marker')).toHaveCount(7);
      await expectSelected(list, 1, 'Piazza della Cisterna');
      await card(list, 7).locator('[data-map-show]').click();
      await expectSelected(list, 7, 'Porta San Giovanni');
      // The town the second page began, and the third goes on with.
      const siena = await drawn(page, 1);
      await expect(siena.locator('.map__marker')).toHaveCount(2);
      await page.getByRole('link', { name: 'Load more' }).click();
      await expect(siena.locator('.map__marker')).toHaveCount(7);
      await expect(siena.locator('[data-row-number]')).toHaveText(['1', '2', '3', '4', '5', '6', '7']);
      await expect(page.locator('[data-map-list]')).toHaveCount(2);
      expect(errors).toEqual([]);
      await expectNoAxeViolations(page, `load more at ${width}`);
      await context.close();
    });

    test('load more without groups: one list and one map, showing every place', async ({ browser }, info) => {
      const { context, page } = await open(browser, info, '/gather/b628_flat', { width, reducedMotion: 'reduce' });
      const list = await drawn(page);
      for (const [cards, pins] of [[10, 9], [15, 14]]) {
        await page.getByRole('link', { name: 'Load more' }).click();
        await expect(list.locator('[data-map-card]')).toHaveCount(cards);
        await expect(list.locator('.map__marker')).toHaveCount(pins);
      }
      await expect(card(list, 15).locator('[data-row-number]')).toHaveText('15');
      await expect(page.locator('[data-map-list]')).toHaveCount(1);
      const box = await list.locator('.map__canvas').boundingBox();
      for (const n of [1, 15]) {
        const at = await centre(pin(list, n));
        expect(at.x > box.x && at.x < box.x + box.width && at.y > box.y && at.y < box.y + box.height, `pin ${n} in view`).toBe(true);
      }
      await context.close();
    });

    test('without script: the numbered list with its links, and no map', async ({ browser }, info) => {
      const { context, page, asked } = await open(browser, info, TOWNS, { width, blockScripts: true });
      await expect(page.locator('[data-map-card]')).toHaveCount(15);
      await expect(page.locator('[data-row-number]').first()).toBeVisible();
      for (const hidden of await page.locator('[data-behaviour="map"], [data-map-show]').all()) await expect(hidden).toBeHidden();
      const first = page.locator('[data-map-card]').first();
      await first.locator('summary').click();
      await expect(first.locator('a.look-maps__link--google')).toBeVisible();
      expect(asked).toEqual([]);
      await expectNoAxeViolations(page, `no script at ${width}`);
      await context.close();
    });

    test('a plugin page ties its own cards to a map', async ({ browser }, info) => {
      const { context, page, errors } = await open(browser, info, '/tpa/map?cards', { width });
      const list = await drawn(page);
      await expect(list.locator('.map__marker')).toHaveCount(4);
      await expectSelected(list, 1, 'Mercato & Duomo, San Gimignano');
      await card(list, 4).locator('[data-map-show]').click();
      await expectSelected(list, 4, 'Volterra');
      await expectCentred(list, 4);
      await pin(list, 3).click();
      await expectSelected(list, 3, 'Monteriggioni');
      await expect(card(list, 3)).toBeInViewport({ ratio: 0.99 });
      expect(errors).toEqual([]);
      await expectNoAxeViolations(page, `a plugin's list at ${width}`);
      await context.close();
    });
  });
}

test('on a wide screen the map stays beside its own list, clear of the sticky bar, and stops at its end', async ({ browser }, info) => {
  const { context, page } = await open(browser, info, TOWNS, { width: 1440 });
  const lists = [await drawn(page, 1), await drawn(page, 0)];
  lists.reverse();
  const boxes = async () => {
    const out = [];
    for (const list of lists) {
      out.push({
        list: await list.locator('[data-rows-list]').boundingBox(),
        map: await list.locator('[data-behaviour="map"]').boundingBox(),
      });
    }
    return out;
  };
  const start = await boxes();
  expect(start[0].map.x, 'beside the list').toBeGreaterThanOrEqual(start[0].list.x + start[0].list.width);
  const height = await page.evaluate(() => document.documentElement.scrollHeight);
  let stuck = 0;
  for (let y = 0; y <= height; y += 150) {
    await page.evaluate((top) => window.scrollTo({ top, behavior: 'instant' }), y);
    // The bar shows or hides on an intersection, a frame after the scroll.
    await page.evaluate(() => new Promise((done) => requestAnimationFrame(() => requestAnimationFrame(done))));
    const bar = await page.locator('[data-sticky-bar]').evaluate((b) => (b.hidden ? 0 : b.getBoundingClientRect().bottom));
    for (const { list, map } of await boxes()) {
      // Never beside another town's list, whatever the scroll.
      expect(map.y).toBeGreaterThanOrEqual(list.y - 1);
      expect(map.y + map.height).toBeLessThanOrEqual(list.y + list.height + 1);
      // Its list scrolled past the bar with room left: the map is in view.
      if (bar > 0 && list.y < bar && list.y + list.height > bar + 16 + map.height) {
        stuck += 1;
        expect(map.y).toBeGreaterThanOrEqual(bar);
        expect(map.y + map.height).toBeLessThanOrEqual(900);
      }
    }
  }
  expect(stuck, 'the map was seen stuck beside its list').toBeGreaterThan(0);
  await context.close();
});

test('on a phone the map is above its list', async ({ browser }, info) => {
  const { context, page } = await open(browser, info, TOWNS, { width: 390 });
  for (const n of [0, 1]) {
    const list = await drawn(page, n);
    const map = await list.locator('[data-behaviour="map"]').boundingBox();
    const cards = await list.locator('[data-rows-list]').boundingBox();
    expect(map.y + map.height).toBeLessThanOrEqual(cards.y);
  }
  await context.close();
});
