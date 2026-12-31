// B629: stored driving routes on a map (docs/design/display.md, "Driving
// routes") in a browser, over what scripts/seed-b629.sh adds: three towns with
// real routes from one house, drawn by a gather through the `map` spread and
// by the `map` look on their item pages, and test_plugin_api's pages
// /tpa/map?routes (a map of places) and /tpa/map?cards&routes (cards tied to
// a map), which write the route data themselves. The tile server is answered
// by the test (map-helpers.mjs), and every other origin refused, so a request
// to a routing service would show in `outside`. Checked at 390 and 1440 pixels
// wide, in Chromium (the `light` project) and WebKit (`npm run test:webkit`).
import { test, expect } from '@playwright/test';
import { expectNoAxeViolations, open } from './map-helpers.mjs';

const WIDTHS = [390, 1440];
const TOWNS = '/gather/b629_places';
const SIENA = '/item/b6290000-0000-4000-8000-000000000303';
const PLUGIN = '/tpa/map?routes';
const PLUGIN_CARDS = '/tpa/map?cards&routes';
const VOLTERRA_TIME = 'About 36 min by car, 31 km';
const MONTERIGGIONI_TIME = 'About 39 min by car, 28 km';
const SIENA_TIME = 'About 1 h 10 min by car, 41 km';

test.beforeEach(async ({}, info) => {
  test.skip(!['light', 'webkit'].includes(info.project.name), 'checked in Chromium (light) and WebKit');
});

/** The page's map, drawn, in view and at rest. */
async function drawn(page) {
  const map = page.locator('[data-behaviour="map"]').first();
  await map.scrollIntoViewIfNeeded();
  await expect(map).toHaveClass(/map--drawn/);
  await expect(map.locator('.map__marker').first()).toBeVisible();
  return map;
}

const pin = (map, name) => map.locator('.map__marker').filter({ hasText: name });
const card = (page, name) => page.locator('[data-map-card]').filter({ hasText: name });
const lines = (map) => map.locator('path.map__line');

/** One route is drawn, outlined, and the label says `time`. */
async function expectRoute(map, time) {
  await expect(map.locator('.map__route')).toHaveText(time);
  await expect(lines(map)).toHaveCount(1);
  await expect(map.locator('path.map__line-edge')).toHaveCount(1);
}

async function expectNoRoute(map) {
  await expect(map.locator('.map__route')).toHaveText('');
  await expect(map.locator('path.map__line, path.map__line-edge')).toHaveCount(0);
}

/** The whole route lies inside the map. */
async function expectRouteInView(map) {
  await expect
    .poll(async () => {
      if (await map.locator('.leaflet-zoom-anim, .leaflet-pan-anim').count()) return 'the map is still moving';
      const [line, box] = [await lines(map).boundingBox(), await map.locator('.map__canvas').boundingBox()];
      return line && line.x >= box.x && line.y >= box.y && line.x + line.width <= box.x + box.width && line.y + line.height <= box.y + box.height;
    })
    .toBe(true);
}

/** The middle of the map's lower left, where no pin and no control is. */
async function emptySpot(map) {
  const box = await map.locator('.map__canvas').boundingBox();
  return { x: box.x + 12, y: box.y + box.height - 60 };
}

/** The pointer off the map and its cards. */
const away = (page) => page.mouse.move(2, 2);
const view = (map) => map.locator('.leaflet-map-pane').evaluate((p) => `${p.style.transform} ${p.querySelector('.leaflet-tile-container')?.style.transform}`);

for (const width of WIDTHS) {
  test.describe(`at ${width} pixels`, () => {
    test('pointing at a pin or its card shows its route and time, one at a time, and leaving hides it', async ({ browser }, info) => {
      const { context, page, errors, outside } = await open(browser, info, TOWNS, { width });
      const map = await drawn(page);
      await expectNoRoute(map);
      const before = await view(map);
      await pin(map, 'Volterra').hover();
      await expectRoute(map, VOLTERRA_TIME);
      await expectRouteInView(map);
      await expectNoAxeViolations(page, `a route on a gather's map at ${width}`);
      await pin(map, 'Siena').hover();
      await expectRoute(map, SIENA_TIME);
      await away(page);
      await expectNoRoute(map);
      await card(page, 'Monteriggioni').getByText('A ring of walls').hover();
      await expectRoute(map, MONTERIGGIONI_TIME);
      await away(page);
      await expectNoRoute(map);
      // Every route fitted: the map never moved.
      expect(await view(map)).toBe(before);
      expect(outside, 'nothing asked of another origin').toEqual([]);
      expect(errors).toEqual([]);
      await context.close();
    });

    test('focusing a pin or something in its card shows its route', async ({ browser }, info) => {
      const { context, page } = await open(browser, info, TOWNS, { width });
      const map = await drawn(page);
      await expect(map.locator('.map__route')).toHaveAttribute('role', 'status');
      // Keyboard focus: a key first, so the browser shows it as such.
      await page.keyboard.press('Shift');
      await pin(map, 'Volterra').focus();
      await expectRoute(map, VOLTERRA_TIME);
      await card(page, 'Siena').locator('[data-map-show]').focus();
      await expectRoute(map, SIENA_TIME);
      await page.keyboard.press('Escape');
      await expectNoRoute(map);
      await pin(map, 'Monteriggioni').focus();
      await expectRoute(map, MONTERIGGIONI_TIME);
      await pin(map, 'Monteriggioni').evaluate((b) => b.blur());
      await expectNoRoute(map);
      await context.close();
    });

    test('a tap shows a route, a second tap or a tap elsewhere hides it', async ({ browser }, info) => {
      const { context, page } = await open(browser, info, TOWNS, { width, hasTouch: true });
      const map = await drawn(page);
      await pin(map, 'Siena').tap();
      await expectRoute(map, SIENA_TIME);
      await expect(map.locator('.map__canvas')).toBeInViewport({ ratio: 0.9 });
      await expectNoAxeViolations(page, `a tapped route at ${width}`);
      await pin(map, 'Siena').tap();
      await expectNoRoute(map);
      await pin(map, 'Siena').tap();
      await expectRoute(map, SIENA_TIME);
      await pin(map, 'Volterra').tap();
      await expectRoute(map, VOLTERRA_TIME);
      const spot = await emptySpot(map);
      await page.touchscreen.tap(spot.x, spot.y);
      await expectNoRoute(map);
      // A finger, then a mouse, on one page.
      await pin(map, 'Siena').hover();
      await expectRoute(map, SIENA_TIME);
      await away(page);
      await expectNoRoute(map);
      // The card itself, the same way; it is selected too.
      const note = card(page, 'Monteriggioni').getByText('A ring of walls');
      await note.tap();
      await expectRoute(map, MONTERIGGIONI_TIME);
      await expect(card(page, 'Monteriggioni')).toHaveAttribute('aria-current', 'true');
      await note.tap();
      await expectNoRoute(map);
      await context.close();
    });

    test('a mouse click selects a place, and the next place pointed at still shows its own', async ({ browser }, info) => {
      const { context, page } = await open(browser, info, TOWNS, { width });
      const map = await drawn(page);
      await pin(map, 'Volterra').click();
      await expect(card(page, 'Volterra')).toHaveAttribute('aria-current', 'true');
      await expectRoute(map, VOLTERRA_TIME);
      await map.scrollIntoViewIfNeeded();
      await pin(map, 'Siena').hover();
      await expectRoute(map, SIENA_TIME);
      // Back to the selected place, then off with a click on the map.
      await away(page);
      await expectRoute(map, VOLTERRA_TIME);
      const spot = await emptySpot(map);
      await page.mouse.click(spot.x, spot.y);
      await expectNoRoute(map);
      // "Show on map" selects too.
      await card(page, 'Monteriggioni').locator('[data-map-show]').click();
      await expectRoute(map, MONTERIGGIONI_TIME);
      await away(page);
      await expectRoute(map, MONTERIGGIONI_TIME);
      await context.close();
    });

    test('the map moves only when the route would not fit, and the route then stays', async ({ browser }, info) => {
      const { context, page } = await open(browser, info, TOWNS, { width });
      const map = await drawn(page);
      for (let i = 0; i < 3; i += 1) {
        await map.getByRole('button', { name: 'Zoom in' }).click();
        await expect(map.locator('.leaflet-zoom-anim')).toHaveCount(0);
      }
      // Siena's pin, an end of its route, is now outside the map.
      const box = await map.locator('.map__canvas').boundingBox();
      const siena = await pin(map, 'Siena').boundingBox();
      const outside = siena.x > box.x + box.width || siena.y > box.y + box.height;
      expect(outside, 'the route does not fit at first').toBe(true);
      const before = await view(map);
      await card(page, 'Siena').getByText('The Campo').hover();
      await expectRoute(map, SIENA_TIME);
      await expectRouteInView(map);
      expect(await view(map)).not.toBe(before);
      await context.close();
    });

    test('the start is a pin of its own, named, and the directions start there too', async ({ browser }, info) => {
      const { context, page } = await open(browser, info, TOWNS, { width });
      const map = await drawn(page);
      const start = map.getByRole('img', { name: 'Start: Casa Ulivo' });
      await expect(start).toBeVisible();
      await expect(map.locator('.map__marker')).toHaveCount(3);
      expect(await start.evaluate((e) => getComputedStyle(e).borderRadius)).not.toBe('50%');
      await expect(card(page, 'Siena').locator('a.look-maps__link--google')).toHaveAttribute('href', /origin=43\.4703,11\.0436&/);
      await context.close();
    });

    test('one place through the look: its route by hover, and by tap with its popup', async ({ browser }, info) => {
      const { context, page } = await open(browser, info, SIENA, { width });
      const map = await drawn(page);
      await expectNoRoute(map);
      await pin(map, 'Siena').hover();
      await expectRoute(map, SIENA_TIME);
      await expectRouteInView(map);
      await expectNoAxeViolations(page, `the look with a route at ${width}`);
      await context.close();

      const touch = await open(browser, info, SIENA, { width, hasTouch: true });
      const tapped = await drawn(touch.page);
      await pin(tapped, 'Siena').tap();
      const popup = tapped.locator('.leaflet-popup');
      await expect(popup).toBeVisible();
      await expect(popup.locator('.map__time')).toHaveText(SIENA_TIME);
      await expectRoute(tapped, SIENA_TIME);
      // The popup says the time: the label does not lie over it.
      await expect(tapped.locator('.map__route')).toHaveClass(/visually-hidden/);
      await expectNoAxeViolations(touch.page, `the look's popup with a route at ${width}`);
      await touch.page.locator('.leaflet-popup-close-button').tap();
      await expectNoRoute(tapped);
      await touch.context.close();
    });

    test('a plugin page of places: pointing, a click with its popup, then pointing at another', async ({ browser }, info) => {
      const { context, page, errors } = await open(browser, info, PLUGIN, { width });
      const map = await drawn(page);
      await expect(map.getByRole('img', { name: 'Start: The house' })).toBeVisible();
      await pin(map, 'Volterra').hover();
      await expectRoute(map, 'About 45 min by car');
      await pin(map, 'Volterra').click();
      const popup = map.locator('.leaflet-popup');
      await expect(popup).toBeVisible();
      // From the pin into its popup and out: one unbroken route.
      await map.locator('path.map__line').evaluate((line) => (line.dataset.first = 'yes'));
      await popup.locator('a.look-maps__link--google').hover();
      await away(page);
      await expect(map.locator('path.map__line[data-first]')).toHaveCount(1);
      await popup.locator('.leaflet-popup-close-button').click();
      await expect(popup).toHaveCount(0);
      await away(page);
      await expectNoRoute(map);
      await pin(map, 'Monteriggioni').hover();
      await expectRoute(map, 'About 1 h 10 min by car, 28 km');
      // A route written latitude first is no route, and no route is none.
      // The card pointing opens may lie over the next pin, so each is left first.
      for (const name of ['viewpoint', 'Mercato']) {
        await away(page);
        await expect(popup).toHaveCount(0);
        await pin(map, name).hover();
        await expect(popup).toContainText(name);
        await expectNoRoute(map);
      }
      await away(page);
      await expect(popup).toHaveCount(0);
      // A time with no route to draw is said in the popup.
      await pin(map, 'viewpoint').click();
      await expect(popup.locator('.map__time')).toHaveText('About 12 min by car');
      await expectNoRoute(map);
      expect(errors).toEqual([]);
      await expectNoAxeViolations(page, `a plugin's map with routes at ${width}`);
      await context.close();
    });

    test('a plugin page of cards: pointing and tapping', async ({ browser }, info) => {
      const { context, page } = await open(browser, info, PLUGIN_CARDS, { width, hasTouch: true });
      const map = await drawn(page);
      await pin(map, 'Volterra').tap();
      await expectRoute(map, 'About 45 min by car');
      await pin(map, 'Volterra').tap();
      await expectNoRoute(map);
      await card(page, 'Monteriggioni').locator('h2').hover();
      await expectRoute(map, 'About 1 h 10 min by car, 28 km');
      await expectNoAxeViolations(page, `a plugin's cards with routes at ${width}`);
      await context.close();
    });

    test('without script each place says its time', async ({ browser }, info) => {
      for (const [path, times] of [
        [TOWNS, [VOLTERRA_TIME, MONTERIGGIONI_TIME, SIENA_TIME]],
        [SIENA, [SIENA_TIME]],
        [PLUGIN, ['About 12 min by car', 'About 1 h 10 min by car, 28 km', 'About 45 min by car']],
      ]) {
        const { context, page } = await open(browser, info, path, { width, blockScripts: true });
        const said = page.locator('.map-list__time, .map__time');
        await expect(said).toHaveText(times);
        for (const each of await said.all()) await expect(each).toBeVisible();
        await expectNoAxeViolations(page, `${path} without script at ${width}`);
        await context.close();
      }
    });
  });
}

test('the line passes under the pins and is outlined', async ({ browser }, info) => {
  const { context, page } = await open(browser, info, TOWNS);
  const map = await drawn(page);
  await pin(map, 'Siena').hover();
  await expectRoute(map, SIENA_TIME);
  const [line, edge] = await map.locator('path.map__line-edge, path.map__line').evaluateAll((all) => {
    const by = (c) => all.find((p) => p.classList.contains(c));
    return ['map__line', 'map__line-edge'].map((c) => {
      const style = getComputedStyle(by(c));
      return { width: Number.parseFloat(style.strokeWidth), colour: style.stroke };
    });
  });
  expect(edge.width).toBeGreaterThan(line.width);
  expect(edge.colour).not.toBe(line.colour);
  const [under, over] = await map.evaluate((m) =>
    ['.leaflet-overlay-pane', '.leaflet-marker-pane'].map((p) => Number(getComputedStyle(m.querySelector(p)).zIndex)),
  );
  expect(under).toBeLessThan(over);
  await context.close();
});

test('the route draws itself in, and with reduced motion is there at once', async ({ browser }, info) => {
  for (const [reducedMotion, name] of [['no-preference', 'map-route-draw'], ['reduce', 'none']]) {
    const { context, page } = await open(browser, info, TOWNS, { reducedMotion });
    const map = await drawn(page);
    await pin(map, 'Volterra').hover();
    await expectRoute(map, VOLTERRA_TIME);
    await expect(lines(map)).toHaveCSS('animation-name', name);
    await context.close();
  }
});

test('the keyboard: the route stays through the popup, and Escape ends both', async ({ browser }, info) => {
  const { context, page } = await open(browser, info, PLUGIN);
  const map = await drawn(page);
  await page.keyboard.press('Shift');
  await pin(map, 'Volterra').focus();
  await page.keyboard.press('Enter');
  await expect(map.locator('.leaflet-popup a.look-maps__link--apple')).toBeFocused();
  await expectRoute(map, 'About 45 min by car');
  await map.locator('.leaflet-popup-close-button').focus();
  await expectRoute(map, 'About 45 min by car');
  await page.keyboard.press('Escape');
  await expect(map.locator('.leaflet-popup')).toHaveCount(0);
  await expect(pin(map, 'Volterra')).toBeFocused();
  await expectNoRoute(map);
  await context.close();
});

test('rows loaded later bring their routes', async ({ browser }, info) => {
  const { context, page } = await open(browser, info, '/gather/b629_more');
  const map = await drawn(page);
  await expect(map.locator('.map__marker')).toHaveCount(1);
  await page.getByRole('link', { name: 'Load more' }).click();
  await expect(map.locator('.map__marker')).toHaveCount(2);
  await pin(map, 'Monteriggioni').hover();
  await expectRoute(map, MONTERIGGIONI_TIME);
  await expectRouteInView(map);
  await context.close();
});

test('with reduced motion the map jumps to a route that would not fit', async ({ browser }, info) => {
  const { context, page } = await open(browser, info, TOWNS, { reducedMotion: 'reduce' });
  const map = await drawn(page);
  for (let i = 0; i < 3; i += 1) await map.getByRole('button', { name: 'Zoom in' }).click();
  await map.evaluate((m) => {
    m.dataset.animated = 'no';
    new MutationObserver(() => {
      if (m.querySelector('.leaflet-zoom-anim, .leaflet-pan-anim')) m.dataset.animated = 'yes';
    }).observe(m, { subtree: true, attributes: true, attributeFilter: ['class'] });
  });
  await card(page, 'Siena').getByText('The Campo').hover();
  await expectRoute(map, SIENA_TIME);
  await expectRouteInView(map);
  await expect(map).toHaveAttribute('data-animated', 'no');
  await context.close();
});
