// B666: a mouse resting on a map's pin opens the card a click opens
// (docs/design/display.md, "Maps"), over test_plugin_api's page
// /tpa/map?routes (four places, two with a route) and the item pages the B627
// and B629 seeds draw with the `map` look. The tile server is answered by the
// test (map-helpers.mjs). Checked at 390 and 1440 pixels wide, in Chromium
// (the `light` project) and WebKit (`npm run test:webkit`).
import { test, expect } from '@playwright/test';
import { expectNoAxeViolations, open } from './map-helpers.mjs';

const WIDTHS = [390, 1440];
const PLUGIN = '/tpa/map?routes';
const SIENA = '/item/b6290000-0000-4000-8000-000000000303';
const SIENA_TIME = 'About 1 h 10 min by car, 41 km';
// One place, and no route to it.
const PLACE = '/item/b5470000-0000-4000-8000-000000000302';
const VOLTERRA_TIME = 'About 45 min by car';
const MONTERIGGIONI_TIME = 'About 1 h 10 min by car, 28 km';
/** Longer than the 100 ms a card takes to open, and the 300 ms to close: what
 * has not happened by then does not. */
const OPENED = 250;
const CLOSED = 450;

test.beforeEach(async ({}, info) => {
  test.skip(!['light', 'webkit'].includes(info.project.name), 'checked in Chromium (light) and WebKit');
});

/** The page's map, drawn, in the middle of the window and at rest. */
async function drawn(page) {
  const map = page.locator('[data-behaviour="map"]').first();
  await map.scrollIntoViewIfNeeded();
  await expect(map).toHaveClass(/map--drawn/);
  await map.locator('.map__canvas').evaluate((c) => c.scrollIntoView({ block: 'center', behavior: 'instant' }));
  await expect(map.locator('.map__marker').first()).toBeVisible();
  await still(map);
  return map;
}

const still = (map) => expect(map.locator('.leaflet-zoom-anim, .leaflet-pan-anim')).toHaveCount(0);
const pin = (map, name) => map.locator('.map__marker').filter({ hasText: name });
const cards = (map) => map.locator('.leaflet-popup').filter({ visible: true });

async function middle(locator) {
  const { x, y, width, height } = await locator.boundingBox();
  return { x: x + width / 2, y: y + height / 2 };
}

/** The mouse moved to the middle of `locator` at once, and left there: on a
 * slow machine a stop on the way may last longer than a card stays open. */
async function pointAt(page, locator) {
  const { x, y } = await middle(locator);
  await page.mouse.move(x, y);
}

/** The one card on show is that of `name`, and says so. */
async function expectCard(map, name) {
  await expect(cards(map).filter({ hasText: name })).toHaveCount(1);
  await expect(cards(map)).toHaveCount(1);
}

async function expectNoCard(map) {
  await expect(cards(map)).toHaveCount(0);
  await expect(map.locator('.map__marker[aria-expanded="true"]')).toHaveCount(0);
}

/** The card lies inside the map, which has come to rest: read twice alike. */
async function expectCardInside(map) {
  let before = '';
  await expect
    .poll(async () => {
      if (await map.locator('.leaflet-zoom-anim, .leaflet-pan-anim').count()) return 'the map is still moving';
      const [card, box] = [await cards(map).boundingBox(), await map.locator('.map__canvas').boundingBox()];
      const now = JSON.stringify(card);
      const same = now === before;
      before = now;
      if (!same) return 'the card was still moving';
      return card && card.x >= box.x && card.y >= box.y && card.x + card.width <= box.x + box.width && card.y + card.height <= box.y + box.height;
    })
    .toBe(true);
}

/** The pointer off the map. */
const away = (page) => page.mouse.move(2, 2);
const focusIn = (page) => page.evaluate(() => document.activeElement.tagName);

/** The map dragged by `dx`, `dy` from a corner no pin is in, without a glide. */
async function drag(page, map, dx, dy) {
  const box = await map.locator('.map__canvas').boundingBox();
  const from = { x: box.x + 12, y: box.y + box.height - 60 };
  await page.mouse.move(from.x, from.y);
  await page.mouse.down();
  await page.mouse.move(from.x + dx, from.y + dy, { steps: 8 });
  // A drag that ends at rest does not glide on.
  await page.waitForTimeout(150);
  await page.mouse.up();
  await still(map);
}

for (const width of WIDTHS) {
  test.describe(`at ${width} pixels`, () => {
    test('pointing at a pin shows its card, with or without a route, and leaving closes it', async ({ browser }, info) => {
      const { context, page, errors, outside } = await open(browser, info, PLUGIN, { width });
      const map = await drawn(page);
      // No card is built before one is asked for.
      await expect(map.locator('.map__popup')).toHaveCount(0);
      await pointAt(page, pin(map, 'Volterra'));
      await expectCard(map, 'Volterra');
      await expect(cards(map).locator('.map__time')).toHaveText(VOLTERRA_TIME);
      await expect(cards(map).locator('a.look-maps__link--google')).toBeVisible();
      await expect(pin(map, 'Volterra')).toHaveAttribute('aria-expanded', 'true');
      // Its route is drawn, and the corner label is for screen readers alone.
      await expect(map.locator('path.map__line')).toHaveCount(1);
      await expect(map.locator('.map__route')).toHaveText(VOLTERRA_TIME);
      await expect(map.locator('.map__route')).toHaveClass(/visually-hidden/);
      expect(await focusIn(page), 'focus stays where it was').toBe('BODY');
      await expectCardInside(map);
      await expectNoAxeViolations(page, `a card opened by pointing at ${width}`);
      await away(page);
      await expectNoCard(map);
      await expect(map.locator('path.map__line')).toHaveCount(0);
      // No route to draw, with a time and without one.
      for (const name of ['viewpoint', 'Mercato']) {
        await pointAt(page, pin(map, name));
        await expectCard(map, name);
        await expect(map.locator('path.map__line')).toHaveCount(0);
        await expectCardInside(map);
        await away(page);
        await expectNoCard(map);
      }
      expect(outside).toEqual([]);
      expect(errors).toEqual([]);
      await context.close();
    });

    test('the mouse moves into the card and its link works; leaving both closes it', async ({ browser }, info) => {
      const { context, page } = await open(browser, info, PLUGIN, { width });
      const map = await drawn(page);
      await pointAt(page, pin(map, 'Volterra'));
      await expectCard(map, 'Volterra');
      await expectCardInside(map);
      const google = cards(map).locator('a.look-maps__link--google');
      // Over the strip of map between the pin and its card.
      const from = await middle(pin(map, 'Volterra'));
      const to = await middle(google);
      await page.mouse.move(from.x, from.y);
      await Promise.all([page.mouse.move(from.x, from.y - 21), page.mouse.move(to.x, to.y)]);
      await page.waitForTimeout(CLOSED);
      await expectCard(map, 'Volterra');
      await expect(map.locator('.map__route')).toHaveText(VOLTERRA_TIME);
      await away(page);
      await expectNoCard(map);
      await pointAt(page, pin(map, 'Volterra'));
      await expectCard(map, 'Volterra');
      await expectCardInside(map);
      await pointAt(page, google);
      const { x, y } = await middle(google);
      await Promise.all([page.waitForURL(/^https:\/\/www\.google\.com\/maps\/dir\//), page.mouse.click(x, y)]);
      await context.close();
    });

    test('straight to another pin shows that one, one card at a time', async ({ browser }, info) => {
      const { context, page } = await open(browser, info, PLUGIN, { width });
      const map = await drawn(page);
      await map.evaluate((m) => {
        window.mostCards = 0;
        new MutationObserver(() => {
          const open = [...m.querySelectorAll('.leaflet-popup')].filter((p) => getComputedStyle(p).visibility === 'visible').length;
          window.mostCards = Math.max(window.mostCards, open);
        }).observe(m, { subtree: true, childList: true, attributes: true });
      });
      await pointAt(page, pin(map, 'Volterra'));
      await expectCard(map, 'Volterra');
      await expectCardInside(map);
      await pointAt(page, pin(map, 'Monteriggioni'));
      await expectCard(map, 'Monteriggioni');
      // The one before is hidden, not left to fade out beside it.
      await expect(cards(map).locator('.map__time')).toHaveText(MONTERIGGIONI_TIME);
      await expect(map.locator('.map__route')).toHaveText(MONTERIGGIONI_TIME);
      expect(await page.evaluate(() => window.mostCards)).toBe(1);
      await context.close();
    });

    test('a click keeps the card, a second closes it', async ({ browser }, info) => {
      const { context, page } = await open(browser, info, PLUGIN, { width });
      const map = await drawn(page);
      const volterra = pin(map, 'Volterra');
      await pointAt(page, volterra);
      await expectCard(map, 'Volterra');
      await expectCardInside(map);
      await pointAt(page, volterra);
      const at = await middle(volterra);
      await page.mouse.click(at.x, at.y);
      await page.waitForTimeout(CLOSED);
      await expectCard(map, 'Volterra');
      // The click closes the maps menus of the page, not this card's.
      await expect(cards(map).locator('a.look-maps__link--google')).toBeVisible();
      await away(page);
      await page.waitForTimeout(CLOSED);
      await expectCard(map, 'Volterra');
      // Another pin pointed at shows its own; leaving it, the kept one is back.
      await pointAt(page, pin(map, 'Monteriggioni'));
      await expectCard(map, 'Monteriggioni');
      await expectCardInside(map);
      await away(page);
      await expectCard(map, 'Volterra');
      await expect(map.locator('.map__route')).toHaveText(VOLTERRA_TIME);
      await expectCardInside(map);
      // The second click, and the mouse still on the pin.
      await pointAt(page, volterra);
      const again = await middle(volterra);
      await page.mouse.click(again.x, again.y);
      await expectNoCard(map);
      await page.mouse.move(again.x + 3, again.y + 2);
      await page.waitForTimeout(OPENED);
      await expectNoCard(map);
      // Kept, then closed with its button.
      await away(page);
      await pointAt(page, volterra);
      await expectCard(map, 'Volterra');
      await page.mouse.click(again.x, again.y);
      await pointAt(page, cards(map).locator('.leaflet-popup-close-button'));
      const close = await middle(cards(map).locator('.leaflet-popup-close-button'));
      await page.mouse.click(close.x, close.y);
      await expectNoCard(map);
      await away(page);
      await page.waitForTimeout(CLOSED);
      await expectNoCard(map);
      await context.close();
    });

    test('Escape closes it, from the pin and from the card, until the mouse has left and returned', async ({ browser }, info) => {
      const { context, page } = await open(browser, info, PLUGIN, { width });
      const map = await drawn(page);
      const volterra = pin(map, 'Volterra');
      await pointAt(page, volterra);
      await expectCard(map, 'Volterra');
      await expectCardInside(map);
      // The map may have moved for the card: the mouse on the pin again.
      await pointAt(page, volterra);
      await page.keyboard.press('Escape');
      await expectNoCard(map);
      await expect(map.locator('.map__route')).toHaveText('');
      expect(await focusIn(page), 'focus stays where it was').toBe('BODY');
      const at = await middle(volterra);
      for (const by of [3, -3, 0]) await page.mouse.move(at.x + by, at.y + by);
      await page.waitForTimeout(OPENED);
      await expectNoCard(map);
      // Just off the pin and back: no further than it takes to leave it.
      await page.mouse.move(at.x - 20, at.y, { steps: 5 });
      await page.mouse.move(at.x, at.y, { steps: 5 });
      await expectCard(map, 'Volterra');
      await pointAt(page, cards(map).locator('.map__time'));
      await page.keyboard.press('Escape');
      await expectNoCard(map);
      await page.waitForTimeout(OPENED);
      await expectNoCard(map);
      await context.close();
    });

    test('a pin at the edge: the map moves just enough, and what comes under a still mouse stays shut', async ({ browser }, info) => {
      const { context, page } = await open(browser, info, PLUGIN, { width });
      const map = await drawn(page);
      const [south, north] = [pin(map, 'Mercato'), pin(map, 'viewpoint')];
      const top = async () => (await map.locator('.map__canvas').boundingBox()).y;
      // How far below the map's top the southern pin must be for its card.
      await pointAt(page, south);
      await expectCard(map, 'Mercato');
      await expectCardInside(map);
      const needs = (await middle(south)).y - (await cards(map).boundingBox()).y + 16;
      await away(page);
      await expectNoCard(map);
      // As much too high as the northern pin is above it: the move the card
      // asks for then brings the northern pin under the mouse.
      const apart = (await middle(south)).y - (await middle(north)).y;
      expect(apart, 'the pins are apart').toBeGreaterThan(40);
      await drag(page, map, 0, (await top()) + needs - apart - (await middle(south)).y);
      const mouse = await middle(south);
      expect(mouse.y, 'the pin is inside the map').toBeGreaterThan(await top());
      await page.mouse.move(mouse.x, mouse.y);
      await expectCard(map, 'Mercato');
      await expectCardInside(map);
      await expect.poll(async () => Math.abs((await cards(map).boundingBox()).y - (await top()) - 16), 'moved no further than needed').toBeLessThan(3);
      const under = await middle(north);
      expect(Math.hypot(under.x - mouse.x, under.y - mouse.y), 'the northern pin came under the mouse').toBeLessThan(12);
      for (const by of [2, -2, 0]) await page.mouse.move(mouse.x + by, mouse.y);
      await page.waitForTimeout(CLOSED);
      await expectCard(map, 'Mercato');
      await expectCardInside(map);
      await context.close();
    });

    test('after the map moved for a card, a short way off its pin still closes it', async ({ browser }, info) => {
      const { context, page } = await open(browser, info, PLUGIN, { width });
      const map = await drawn(page);
      const south = pin(map, 'Mercato');
      await pointAt(page, south);
      await expectCard(map, 'Mercato');
      await expectCardInside(map);
      const box = await map.locator('.map__canvas').boundingBox();
      const needs = (await middle(south)).y - (await cards(map).boundingBox()).y + 16;
      await away(page);
      await expectNoCard(map);
      // Ten pixels too high: the map moves by ten, and the mouse is on the pin.
      await drag(page, map, 0, box.y + needs - 10 - (await middle(south)).y);
      const mouse = await middle(south);
      await page.mouse.move(mouse.x, mouse.y);
      await expectCard(map, 'Mercato');
      await expectCardInside(map);
      await expect.poll(async () => Math.abs((await middle(south)).y - mouse.y - 10), 'the map moved by ten').toBeLessThan(3);
      await page.mouse.move(mouse.x + 2, mouse.y);
      await page.waitForTimeout(CLOSED);
      await expectCard(map, 'Mercato');
      // Off the pin, sideways, by less than it takes to point at another.
      await page.mouse.move(mouse.x + 20, mouse.y);
      const hit = await page.evaluate(([x, y]) => document.elementFromPoint(x, y).closest('.map__marker, .leaflet-popup') === null, [mouse.x + 20, mouse.y]);
      expect(hit, 'nothing but the map is under the mouse').toBe(true);
      await expectNoCard(map);
      await context.close();
    });

    test('an item page: the card by pointing, its route or none', async ({ browser }, info) => {
      const { context, page } = await open(browser, info, SIENA, { width });
      const map = await drawn(page);
      await pointAt(page, pin(map, 'Siena'));
      await expectCard(map, 'Siena');
      await expect(cards(map).locator('.map__time')).toHaveText(SIENA_TIME);
      await expect(map.locator('path.map__line')).toHaveCount(1);
      await expectCardInside(map);
      await expectNoAxeViolations(page, `the look's card opened by pointing at ${width}`);
      const link = cards(map).locator('a.look-maps__link--google');
      // On a short map the links scroll inside the card.
      await link.evaluate((a) => a.scrollIntoView({ block: 'nearest', behavior: 'instant' }));
      await pointAt(page, link);
      await page.waitForTimeout(CLOSED);
      await expectCard(map, 'Siena');
      await away(page);
      await expectNoCard(map);
      // Escape, the mouse still on the pin, then gone and back.
      const siena = pin(map, 'Siena');
      await pointAt(page, siena);
      await expectCard(map, 'Siena');
      await expectCardInside(map);
      await pointAt(page, siena);
      await page.keyboard.press('Escape');
      await expectNoCard(map);
      const at = await middle(siena);
      await page.mouse.move(at.x + 3, at.y + 3);
      await page.waitForTimeout(OPENED);
      await expectNoCard(map);
      await away(page);
      await pointAt(page, siena);
      await expectCard(map, 'Siena');
      // A click keeps it, a second closes it.
      await page.mouse.click(at.x, at.y);
      await away(page);
      await page.waitForTimeout(CLOSED);
      await expectCard(map, 'Siena');
      await page.mouse.click(at.x, at.y);
      await expectNoCard(map);
      await away(page);
      // Its pin close to the top edge, and its link followed.
      await drag(page, map, 0, (await map.locator('.map__canvas').boundingBox()).y + 40 - at.y);
      await pointAt(page, siena);
      await expectCard(map, 'Siena');
      await expectCardInside(map);
      await link.evaluate((a) => a.scrollIntoView({ block: 'nearest', behavior: 'instant' }));
      await pointAt(page, link);
      const { x, y } = await middle(link);
      await Promise.all([page.waitForURL(/^https:\/\/www\.google\.com\/maps\/dir\//), page.mouse.click(x, y)]);
      await context.close();

      const plain = await open(browser, info, PLACE, { width });
      const single = await drawn(plain.page);
      await pointAt(plain.page, single.locator('.map__marker'));
      await expectCard(single, 'Mercato & Duomo');
      await expectCardInside(single);
      await away(plain.page);
      await expectNoCard(single);
      await plain.context.close();
    });

    test('touch: one tap opens the card once, and it stays', async ({ browser }, info) => {
      const { context, page } = await open(browser, info, PLUGIN, { width, hasTouch: true });
      const map = await drawn(page);
      await map.evaluate((m) => {
        window.opened = [];
        for (const button of m.querySelectorAll('.map__marker')) {
          new MutationObserver(() => window.opened.push(button.getAttribute('aria-expanded')))
            .observe(button, { attributes: true, attributeFilter: ['aria-expanded'] });
        }
      });
      await pin(map, 'viewpoint').tap();
      await expectCard(map, 'viewpoint');
      await page.waitForTimeout(CLOSED);
      await expectCard(map, 'viewpoint');
      await expectCardInside(map);
      expect(await page.evaluate(() => window.opened), 'opened once').toEqual(['true']);
      await pin(map, 'viewpoint').tap();
      await expectNoCard(map);
      await page.waitForTimeout(OPENED);
      await expectNoCard(map);
      // A mouse on the same page, after the finger, and not first seen where
      // the finger was: a browser makes up mouse events there.
      const start = await map.locator('.map__canvas').boundingBox();
      await page.mouse.move(start.x + 12, start.y + start.height - 60);
      await pointAt(page, pin(map, 'viewpoint'));
      await expectCard(map, 'viewpoint');
      await away(page);
      await expectNoCard(map);
      await context.close();
    });

    test('the keyboard: Enter opens and moves focus in, Escape gives it back', async ({ browser }, info) => {
      const { context, page } = await open(browser, info, PLUGIN, { width });
      const map = await drawn(page);
      await page.keyboard.press('Shift');
      await pin(map, 'Volterra').focus();
      // Focus alone draws the route and says the time, and opens nothing.
      await expect(map.locator('.map__route')).toHaveText(VOLTERRA_TIME);
      await expect(map.locator('.map__route')).not.toHaveClass(/visually-hidden/);
      await page.waitForTimeout(OPENED);
      await expectNoCard(map);
      await page.keyboard.press('Enter');
      await expect(cards(map).locator('a.look-maps__link--apple')).toBeFocused();
      await page.keyboard.press('Escape');
      await expectNoCard(map);
      await expect(pin(map, 'Volterra')).toBeFocused();
      // With its card open by pointing, Enter keeps it and moves focus in.
      await pointAt(page, pin(map, 'Volterra'));
      await expectCard(map, 'Volterra');
      await expect(pin(map, 'Volterra')).toBeFocused();
      await page.keyboard.press('Enter');
      await expect(cards(map).locator('a.look-maps__link--apple')).toBeFocused();
      await away(page);
      await page.waitForTimeout(CLOSED);
      await expectCard(map, 'Volterra');
      await expect(cards(map).locator('a.look-maps__link--apple')).toBeFocused();
      await context.close();
    });
  });
}

test('focus moved into a card opened by pointing keeps it', async ({ browser }, info) => {
  const { context, page } = await open(browser, info, PLUGIN);
  const map = await drawn(page);
  await pointAt(page, pin(map, 'Volterra'));
  await expectCard(map, 'Volterra');
  await page.keyboard.press('Shift');
  const link = cards(map).locator('a.look-maps__link--google');
  await link.focus();
  await away(page);
  await page.waitForTimeout(CLOSED);
  await expectCard(map, 'Volterra');
  await expect(link).toBeFocused();
  // Escape in a card gives focus back to its pin.
  await page.keyboard.press('Escape');
  await expectNoCard(map);
  await expect(pin(map, 'Volterra')).toBeFocused();
  await context.close();
});

for (const reducedMotion of ['no-preference', 'reduce']) {
  test(`focus in a kept card is back after another was pointed at (motion: ${reducedMotion})`, async ({ browser }, info) => {
    const { context, page, errors } = await open(browser, info, PLUGIN, { reducedMotion });
    const map = await drawn(page);
    await page.keyboard.press('Shift');
    await pin(map, 'Volterra').focus();
    await page.keyboard.press('Enter');
    await expect(cards(map).locator('a.look-maps__link--apple')).toBeFocused();
    const google = cards(map).filter({ hasText: 'Volterra' }).locator('a.look-maps__link--google');
    await google.focus();
    await expectCardInside(map);
    await pointAt(page, pin(map, 'Monteriggioni'));
    await expectCard(map, 'Monteriggioni');
    // Its card gone for now, focus waits on the pin; the route is the shown card's.
    await expect(pin(map, 'Volterra')).toBeFocused();
    await expect(map.locator('.map__route')).toHaveText(MONTERIGGIONI_TIME);
    await page.waitForTimeout(CLOSED);
    await expectCard(map, 'Monteriggioni');
    await away(page);
    await expectCard(map, 'Volterra');
    await expect(google).toBeFocused();
    await expect(map.locator('.map__route')).toHaveText(VOLTERRA_TIME);
    expect(errors).toEqual([]);
    await context.close();
  });
}

test('with reduced motion the map jumps to make room for the card', async ({ browser }, info) => {
  const { context, page } = await open(browser, info, PLUGIN, { width: 390, reducedMotion: 'reduce' });
  const map = await drawn(page);
  await map.evaluate((m) => {
    m.dataset.animated = 'no';
    new MutationObserver(() => {
      if (m.querySelector('.leaflet-zoom-anim, .leaflet-pan-anim, .leaflet-fade-anim')) m.dataset.animated = 'yes';
    }).observe(m, { subtree: true, attributes: true, attributeFilter: ['class'] });
  });
  const pane = map.locator('.leaflet-map-pane');
  const before = await pane.getAttribute('style');
  await pointAt(page, pin(map, 'viewpoint'));
  await expectCard(map, 'viewpoint');
  await expectCardInside(map);
  expect(await pane.getAttribute('style'), 'the map made room').not.toBe(before);
  await expect(map).toHaveAttribute('data-animated', 'no');
  await context.close();
});

test("a list's map opens no card on its pins", async ({ browser }, info) => {
  const { context, page } = await open(browser, info, '/tpa/map?cards&routes');
  const map = await drawn(page);
  await pointAt(page, pin(map, 'Volterra'));
  await expect(map.locator('.map__route')).toHaveText(VOLTERRA_TIME);
  await page.waitForTimeout(OPENED);
  await expectNoCard(map);
  await expect(map.locator('.map__route')).not.toHaveClass(/visually-hidden/);
  await context.close();
});
