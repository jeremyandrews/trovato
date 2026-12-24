// B547: the page wide lightbox, the `open_in_maps` look and the sticky bar
// (docs/design/display.md, sections 2 and 4; docs/design/themes.md, "The
// sticky bar") in a browser, over the holiday house scripts/seed-b547.sh
// writes: 21 photos of three rooms in two gallery spreads whose lightbox is
// one sequence (`/gather/b547_house`, the Living room tile in Content top,
// the Kitchen and Garden gather below it), a gallery that keeps its own
// (`/gather/b547_self`), and six places drawn with `open_in_maps`.
//
// Each check runs at 390 and 1440 pixels wide, in Chromium (the `light`
// project) and in WebKit (the `webkit` project, `npm run test:webkit`).
// The sticky bar is turned on through the customise screen first, as a
// site builder would, and off again after.
import { test, expect } from '@playwright/test';
import AxeBuilder from '@axe-core/playwright';

const TAGS = ['wcag2a', 'wcag2aa', 'wcag21a', 'wcag21aa', 'wcag22a', 'wcag22aa'];
const TOTAL = 21;
const WIDTHS = [390, 1440];
const HOUSE = { lat: '43.4703', lon: '11.0436' };

test.beforeEach(async ({}, info) => {
  test.skip(!['light', 'webkit'].includes(info.project.name), 'checked in Chromium (light) and WebKit');
});

async function expectNoAxeViolations(page, label) {
  const results = await new AxeBuilder({ page }).withTags(TAGS).analyze();
  const found = results.violations.map((v) => `${v.id}: ${v.nodes.map((n) => n.target.join(' ')).join(', ')}`);
  expect(found, `${label}: axe violations`).toEqual([]);
}

async function open(browser, info, path, { width = 1440, blockScripts = false, ...options } = {}) {
  const context = await browser.newContext({
    baseURL: info.project.use.baseURL,
    storageState: '.auth/admin.json',
    viewport: { width, height: width < 768 ? 844 : 900 },
    ...options,
  });
  const page = await context.newPage();
  if (blockScripts) await page.route(/\.m?js(\?|$)/, (route) => route.abort());
  // The maps are navigations to other origins: answered here, never loaded.
  await page.route(/^https:\/\/(maps\.apple\.com|www\.google\.com|www\.openstreetmap\.org)\//, (route) =>
    route.fulfill({ status: 200, contentType: 'text/html', body: '<!doctype html><title>maps</title><p>maps</p>' }),
  );
  const errors = [];
  page.on('pageerror', (e) => errors.push(e.message));
  const response = await page.goto(path, { waitUntil: 'networkidle' });
  expect(response.status(), path).toBe(200);
  return { context, page, errors };
}

/** The sticky bar on or off, through the customise screen. */
async function setStickyBar(browser, info, on) {
  const context = await browser.newContext({ baseURL: info.project.use.baseURL, storageState: '.auth/admin.json' });
  const page = await context.newPage();
  const response = await page.goto('/admin/appearance/customise?theme=stock');
  expect(response.status()).toBe(200);
  const box = page.locator('#customise-sticky-bar');
  if ((await box.isChecked()) !== on) await box.setChecked(on);
  // The save answers with a redirect to the screen saying so; wait for it,
  // or the next visit races the post.
  await Promise.all([
    page.waitForURL(/said=saved/),
    page.locator('button[name="op"][value^="save"]').first().click(),
  ]);
  await page.goto('/admin/appearance/customise?theme=stock');
  await expect(page.locator('#customise-sticky-bar')).toBeChecked({ checked: on });
  await context.close();
}

test.beforeAll(async ({ browser }, info) => {
  if (!['light', 'webkit'].includes(info.project.name)) return;
  await setStickyBar(browser, info, true);
});

test.afterAll(async ({ browser }, info) => {
  if (!['light', 'webkit'].includes(info.project.name)) return;
  await setStickyBar(browser, info, false);
});

const counter = (page) => page.locator('.lightbox__counter');
const group = (page) => page.locator('.lightbox__group');
const caption = (page) => page.locator('.lightbox__text');
/** The gallery link of room `room`, nth in it (0 based). */
const roomLink = (page, room, nth = 0) =>
  page.locator(`[data-lightbox-group="${room}"] a[data-lightbox-item]`).nth(nth);

for (const width of WIDTHS) {
  test.describe(`at ${width}`, () => {
    test('one sequence across both galleries: counter, group label and caption; it crosses spreads and loops', async ({ browser }, info) => {
      const { context, page, errors } = await open(browser, info, '/gather/b547_house', { width });
      // Two spreads, three group headings, every link in one page sequence.
      await expect(page.locator('[data-lightbox-set][data-sequence="page"]')).toHaveCount(2);
      await expect(page.locator('a[data-lightbox-item]')).toHaveCount(TOTAL);

      // The first Kitchen photo: in the second spread, the eighth of the page.
      const kitchen = roomLink(page, 'Kitchen');
      await kitchen.click();
      await expect(counter(page)).toHaveText(`8 of ${TOTAL}`);
      await expect(group(page)).toHaveText('Kitchen');
      await expect(caption(page)).toHaveText('The range and its copper pans');
      await expect(page.locator('.lightbox__status')).toHaveText(`Kitchen. The range and its copper pans. 8 of ${TOTAL}`);
      await expect(page.locator('dialog.lightbox')).toHaveAttribute('aria-labelledby', 'lightbox-caption');
      await expectNoAxeViolations(page, `lightbox in group two at ${width}`);

      // Back to the last of group one, in the other spread, and on again.
      await page.keyboard.press('ArrowLeft');
      await expect(counter(page)).toHaveText(`7 of ${TOTAL}`);
      await expect(group(page)).toHaveText('Living room');
      await expect(caption(page)).toHaveText('Evening with the shutters half open');
      await page.locator('.lightbox__next').click();
      await expect(counter(page)).toHaveText(`8 of ${TOTAL}`);
      await expect(group(page)).toHaveText('Kitchen');

      // Escape gives focus back to the link that opened it.
      await page.keyboard.press('Escape');
      await expect(page.locator('dialog.lightbox')).not.toBeVisible();
      await expect(kitchen).toBeFocused();

      // The last image's next is the first.
      await roomLink(page, 'Garden', 6).click();
      await expect(counter(page)).toHaveText(`${TOTAL} of ${TOTAL}`);
      await expect(caption(page)).toHaveText('Chairs under the fig tree');
      await page.locator('.lightbox__next').click();
      await expect(counter(page)).toHaveText(`1 of ${TOTAL}`);
      await expect(group(page)).toHaveText('Living room');
      await expect(caption(page)).toHaveText('The sofa by the fireplace');
      await page.locator('.lightbox__previous').click();
      await expect(counter(page)).toHaveText(`${TOTAL} of ${TOTAL}`);
      expect(errors).toEqual([]);
      await context.close();
    });

    test('a `self` gallery steps within its own spread', async ({ browser }, info) => {
      const { context, page, errors } = await open(browser, info, '/gather/b547_self', { width });
      await expect(page.locator('[data-lightbox-set][data-sequence="self"]')).toHaveCount(1);
      await roomLink(page, 'Garden').click();
      await expect(counter(page)).toHaveText('1 of 7');
      await expect(group(page)).toHaveText('Garden');
      await page.keyboard.press('ArrowLeft');
      await expect(counter(page)).toHaveText('7 of 7');
      await expect(caption(page)).toHaveText('Chairs under the fig tree');
      await page.keyboard.press('ArrowRight');
      await expect(counter(page)).toHaveText('1 of 7');
      await page.keyboard.press('Escape');
      // The page sequence gallery beside it counts only its own page images.
      await roomLink(page, 'Living room').click();
      await expect(counter(page)).toHaveText('1 of 7');
      await expect(group(page)).toHaveText('Living room');
      expect(errors).toEqual([]);
      await context.close();
    });

    test('a move is a 240 ms crossfade with a 32 px drift; five rapid presses land on the fifth image', async ({ browser }, info) => {
      const { context, page } = await open(browser, info, '/gather/b547_house', { width });
      await roomLink(page, 'Living room').click();
      await expect(counter(page)).toHaveText(`1 of ${TOTAL}`);
      // The press and the reading in one task, so no round trip to the
      // browser can outlast the transition being read.
      const moving = await page.evaluate(() => {
        document.querySelector('.lightbox__next').click();
        const entering = document.querySelector('.lightbox__image[data-entering]');
        const leaving = document.querySelector('.lightbox__image[data-leaving]');
        const tx = (el) => new DOMMatrixReadOnly(getComputedStyle(el).transform).m41;
        return {
          duration: getComputedStyle(entering).transitionDuration,
          timing: getComputedStyle(entering).transitionTimingFunction,
          from: entering.style.transform,
          enteringX: tx(entering),
          leavingTo: leaving.style.transform,
        };
      });
      expect(moving.duration).toBe('0.24s, 0.24s');
      expect(moving.timing).toContain('ease-out');
      expect(moving.from).toBe('none');
      // On its way from 32 px to the right: somewhere in (0, 32].
      expect(moving.enteringX).toBeGreaterThan(0);
      expect(moving.enteringX).toBeLessThanOrEqual(32);
      expect(moving.leavingTo).toBe('translateX(-32px)');
      await expect(page.locator('.lightbox__image')).toHaveCount(1);
      expect(await page.evaluate(() => getComputedStyle(document.querySelector('.lightbox__image')).transform)).toMatch(/none|matrix\(1, 0, 0, 1, 0, 0\)/);

      // Five presses from the last image, faster than any move, and then
      // two more each a few frames into the move before: each one cancels
      // the one before, so at most two images are ever on stage, the frame
      // on screen is never dropped (the images on stage cover as much of
      // it after a press as before), and it comes to rest on the seventh
      // with nothing left running.
      await page.keyboard.press('Escape');
      await roomLink(page, 'Garden', 6).click();
      await expect(counter(page)).toHaveText(`${TOTAL} of ${TOTAL}`);
      const run = await page.evaluate(async () => {
        const cover = () => {
          let clear = 1;
          for (const el of document.querySelectorAll('.lightbox__image')) clear *= 1 - Number.parseFloat(getComputedStyle(el).opacity);
          return 1 - clear;
        };
        const frame = () => new Promise((resolve) => requestAnimationFrame(() => resolve()));
        let most = 0;
        let drop = 0;
        const press = () => {
          const before = cover();
          document.querySelector('.lightbox__next').click();
          drop = Math.max(drop, before - cover());
          most = Math.max(most, document.querySelectorAll('.lightbox__image').length);
        };
        for (let i = 0; i < 5; i += 1) press();
        for (let i = 0; i < 2; i += 1) {
          for (let f = 0; f < 4; f += 1) await frame();
          press();
        }
        return { most, drop };
      });
      expect(run.most).toBeLessThanOrEqual(2);
      expect(run.drop).toBeLessThan(0.01);
      await expect(counter(page)).toHaveText(`7 of ${TOTAL}`);
      await expect(page.locator('.lightbox__image')).toHaveCount(1);
      expect(await page.evaluate(() => document.getAnimations().filter((a) => a.playState === 'running').length)).toBe(0);
      await context.close();
    });

    test('with reduced motion a move is a 120 ms fade with no drift', async ({ browser }, info) => {
      const { context, page } = await open(browser, info, '/gather/b547_house', { width, reducedMotion: 'reduce' });
      await roomLink(page, 'Living room').click();
      await expect(counter(page)).toHaveText(`1 of ${TOTAL}`);
      const moving = await page.evaluate(() => {
        document.querySelector('.lightbox__next').click();
        const entering = document.querySelector('.lightbox__image[data-entering]');
        const leaving = document.querySelector('.lightbox__image[data-leaving]');
        const style = getComputedStyle(entering);
        return {
          property: style.transitionProperty,
          duration: style.transitionDuration,
          entering: style.transform,
          leaving: leaving ? getComputedStyle(leaving).transform : 'none',
        };
      });
      expect(moving.property).toBe('opacity');
      expect(moving.duration).toBe('0.12s');
      expect(moving.entering).toBe('none');
      expect(moving.leaving).toBe('none');
      await expect(counter(page)).toHaveText(`2 of ${TOTAL}`);
      await context.close();
    });

    test('the dialog shows the loaded thumbnail at full size, then the full file in place', async ({ browser }, info) => {
      const { context, page } = await open(browser, info, '/gather/b547_house', { width });
      // The full file gets an address of its own here, held back by the
      // test server until released and then answered with an image of its
      // own size (2000 by 1500), so the swap is seen to happen and to
      // bring a decoded full file.
      const FULL = '<svg xmlns="http://www.w3.org/2000/svg" width="2000" height="1500" viewBox="0 0 4 3"><rect width="4" height="3" fill="#7a8b5c"/></svg>';
      const link = roomLink(page, 'Kitchen', 2);
      await link.scrollIntoViewIfNeeded();
      await expect.poll(() => link.evaluate((a) => a.querySelector('img').complete && a.querySelector('img').naturalWidth > 0)).toBe(true);
      // The thumbnail is drawn from a srcset, so its naturalWidth is scaled
      // by the density the browser picked; the file's own width is read
      // from the source it loaded.
      const thumb = await link.evaluate(async (a) => {
        const src = a.querySelector('img').currentSrc;
        const probe = new Image();
        probe.src = src;
        await probe.decode();
        return { src, width: probe.naturalWidth };
      });
      const thumbWidth = thumb.width;
      expect(thumbWidth).not.toBe(2000);
      const full = await link.evaluate((a) => {
        a.href = `${a.getAttribute('href')}?full=1`;
        return a.getAttribute('href');
      });
      let release;
      const held = new Promise((resolve) => { release = resolve; });
      await page.route(/\?full=1$/, async (route) => {
        await held;
        await route.fulfill({ status: 200, contentType: 'image/svg+xml', body: FULL });
      });
      await link.click();
      const stage = page.locator('.lightbox__image');
      await expect(stage).toHaveCount(1);
      const first = await stage.evaluate((img) => ({
        src: img.getAttribute('src'),
        loaded: img.complete && img.naturalWidth > 0,
        natural: img.naturalWidth,
        box: img.getBoundingClientRect().toJSON(),
      }));
      expect(first.src).not.toBe(full);
      expect(first.src).toBe(thumb.src);
      expect(first.loaded).toBe(true);
      expect(first.natural).toBe(thumbWidth);
      // The box is the stage: as large as the dialog allows, not the
      // thumbnail's cell.
      const cell = await link.evaluate((a) => a.getBoundingClientRect().toJSON());
      expect(first.box.width).toBeGreaterThan(cell.width);
      // Held back, the full file is not swapped in early.
      await page.waitForTimeout(300);
      expect(await stage.getAttribute('src')).toBe(first.src);
      release();
      await expect(stage).toHaveAttribute('src', full, { timeout: 10_000 });
      const after = await stage.evaluate(async (img) => {
        await img.decode();
        return { natural: [img.naturalWidth, img.naturalHeight], box: img.getBoundingClientRect().toJSON() };
      });
      expect(after.natural).toEqual([2000, 1500]);
      expect(after.box.width).toBe(first.box.width);
      expect(after.box.height).toBe(first.box.height);
      await context.close();
    });

    test('a full file seen long ago opens on its thumbnail again, not on an empty stage', async ({ browser }, info) => {
      const { context, page } = await open(browser, info, '/gather/b547_house', { width });
      // The dialog keeps only the last few full files ready to draw; one it
      // let go of may have to be fetched again, so it opens on the loaded
      // thumbnail, never on an image that is not there yet. The first Living
      // room photo's full file gets an address of its own.
      const link = roomLink(page, 'Living room');
      await expect.poll(() => link.evaluate((a) => a.querySelector('img').complete && a.querySelector('img').naturalWidth > 0)).toBe(true);
      const full = await link.evaluate((a) => {
        a.href = `${a.getAttribute('href')}?seen=1`;
        return a.getAttribute('href');
      });
      await link.click();
      await expect(page.locator('.lightbox__image')).toHaveAttribute('src', full, { timeout: 10_000 });
      // On through ten more images, each shown in full before the next, so
      // that many others have been decoded since; then back to the first.
      for (let n = 2; n <= 11; n += 1) {
        await page.locator('.lightbox__next').click();
        await expect(counter(page)).toHaveText(`${n} of ${TOTAL}`);
        await expect.poll(() => page.evaluate((at) => {
          const href = document.querySelectorAll('a[data-lightbox-item]')[at].getAttribute('href');
          return document.querySelector('.lightbox__image:not([data-leaving])').getAttribute('src') === href;
        }, n - 1)).toBe(true);
      }
      await page.keyboard.press('Escape');
      // The dialog's `close` event, a task after Escape, empties the stage.
      await expect(page.locator('.lightbox__image')).toHaveCount(0);
      // What the dialog draws first, read in the task that opens it.
      const first = await link.evaluate((a) => {
        a.click();
        const img = document.querySelector('.lightbox__image');
        return { src: img.getAttribute('src'), thumb: a.querySelector('img').currentSrc };
      });
      expect(first.src).not.toBe(full);
      expect(first.src).toBe(first.thumb);
      await expect(page.locator('.lightbox__image')).toHaveAttribute('src', full, { timeout: 10_000 });
      // Just seen, it is kept: closed and opened again, it is drawn in full
      // at once.
      await page.keyboard.press('Escape');
      // The dialog's `close` event, a task after Escape, empties the stage.
      await expect(page.locator('.lightbox__image')).toHaveCount(0);
      const again = await link.evaluate((a) => {
        a.click();
        return document.querySelector('.lightbox__image').getAttribute('src');
      });
      expect(again).toBe(full);
      await context.close();
    });

    test('open in maps: Apple and Google driving links from the house, keyboard operable', async ({ browser }, info) => {
      const { context, page, errors } = await open(browser, info, '/gather/b547_house', { width });
      const menus = page.locator('details[data-behaviour="open_in_maps"]');
      await expect(menus).toHaveCount(6);
      const market = menus.nth(1);
      const button = market.locator('summary');
      await expect(button.locator('.look-maps__label')).toHaveText('Mercato & Duomo, San Gimignano');
      const apple = market.locator('a.look-maps__link--apple');
      const google = market.locator('a.look-maps__link--google');
      await expect(apple).toHaveAttribute('href', `https://maps.apple.com/directions?source=${HOUSE.lat},${HOUSE.lon}&destination=43.4677,11.0432&mode=driving`);
      await expect(google).toHaveAttribute('href', `https://www.google.com/maps/dir/?api=1&origin=${HOUSE.lat},${HOUSE.lon}&destination=43.4677,11.0432&travelmode=driving`);
      // The label is escaped in the markup, not cut at its ampersand.
      expect(await market.evaluate((d) => d.outerHTML)).toContain('Mercato &amp; Duomo, San Gimignano');

      // Keyboard: Enter opens, Down moves through the links, Escape closes
      // and gives focus back to the button.
      await button.focus();
      await page.keyboard.press('Enter');
      await expect(market).toHaveAttribute('open', '');
      await page.keyboard.press('ArrowDown');
      await expect(apple).toBeFocused();
      await expect(apple).toHaveAccessibleName(/^Open in Apple Maps ?: Mercato & Duomo, San Gimignano$/);
      await page.keyboard.press('ArrowDown');
      await expect(google).toBeFocused();
      await expectNoAxeViolations(page, `maps menu open at ${width}`);
      await page.keyboard.press('Escape');
      await expect(market).not.toHaveAttribute('open', '');
      await expect(button).toBeFocused();

      // A click outside closes it; opening one closes the other.
      await button.click();
      await expect(market).toHaveAttribute('open', '');
      // The open menu lies over the next button, so the next is opened by
      // keyboard.
      await menus.nth(2).locator('summary').focus();
      await page.keyboard.press('Enter');
      await expect(menus.nth(2)).toHaveAttribute('open', '');
      await expect(market).not.toHaveAttribute('open', '');
      await page.locator('.gather-query__title').click();
      await expect(menus.nth(2)).not.toHaveAttribute('open', '');

      // Opened with the pointer, Escape closes it wherever focus is.
      await button.click();
      await expect(market).toHaveAttribute('open', '');
      await page.evaluate(() => document.activeElement.blur());
      await page.keyboard.press('Escape');
      await expect(market).not.toHaveAttribute('open', '');

      // Enter on a link navigates.
      await button.click();
      await apple.focus();
      await Promise.all([page.waitForURL(/^https:\/\/maps\.apple\.com\/directions\?/), page.keyboard.press('Enter')]);
      expect(page.url()).toContain('mode=driving');
      expect(errors).toEqual([]);
      await context.close();
    });

    test('open in maps: of two menus opened at once, the one opened last stays', async ({ browser }, info) => {
      const { context, page, errors } = await open(browser, info, '/gather/b547_house', { width });
      const menus = page.locator('details[data-behaviour="open_in_maps"]');
      // Both open before the page hears of either, as on a busy machine.
      const after = await menus.evaluateAll(async (all) => {
        all[1].open = true;
        all[2].open = true;
        // Past both menus' `toggle` events, which are tasks of their own.
        await Promise.all([1, 2].map((n) => new Promise((done) => all[n].addEventListener('toggle', done, { once: true }))));
        await new Promise((done) => setTimeout(done, 0));
        return all.map((menu) => menu.open);
      });
      expect(after).toEqual([false, false, true, false, false, false]);
      expect(errors).toEqual([]);
      await context.close();
    });

    test('open in maps without script: the menu opens and its links navigate', async ({ browser }, info) => {
      const { context, page } = await open(browser, info, '/gather/b547_house', { width, blockScripts: true });
      const market = page.locator('details[data-behaviour="open_in_maps"]').nth(1);
      await market.locator('summary').click();
      await expect(market).toHaveAttribute('open', '');
      await Promise.all([
        page.waitForURL(/^https:\/\/www\.google\.com\/maps\/dir\//),
        market.locator('a.look-maps__link--google').click(),
      ]);
      expect(page.url()).toContain('travelmode=driving');
      await context.close();
    });

    test('a tap on a maps link navigates, standalone and inside a map popup', async ({ browser }, info) => {
      test.skip(width !== 390, 'the touch check is the phone width');
      for (const where of ['standalone', 'popup']) {
        const { context, page, errors } = await open(browser, info, '/gather/b547_house', { width, hasTouch: true, isMobile: info.project.name !== 'firefox' });
        let menu = page.locator('details[data-behaviour="open_in_maps"]').nth(3);
        if (where === 'popup') {
          // A container that behaves as a map library's pin popup does: it
          // stops pointer, touch and click events from reaching the map
          // behind it (Leaflet's `L.DomEvent.disableClickPropagation`), and
          // the map below closes the popup on a click that reaches it.
          await page.evaluate(() => {
            const map = document.createElement('div');
            map.id = 'mimic-map';
            map.style.cssText = 'position:fixed;inset:0;background:rgb(0 0 0 / 0.2);z-index:50';
            const popup = document.createElement('div');
            popup.className = 'mimic-popup';
            popup.style.cssText = 'position:absolute;top:120px;left:20px;padding:12px;background:#fff;min-height:260px';
            for (const type of ['pointerdown', 'mousedown', 'touchstart', 'click', 'dblclick']) {
              popup.addEventListener(type, (event) => event.stopPropagation());
            }
            map.addEventListener('click', () => map.remove());
            popup.append(document.querySelectorAll('details[data-behaviour="open_in_maps"]')[3]);
            map.append(popup);
            document.body.append(map);
          });
          menu = page.locator('.mimic-popup details[data-behaviour="open_in_maps"]');
        }
        await menu.locator('summary').tap();
        await expect(menu).toHaveAttribute('open', '');
        const apple = menu.locator('a.look-maps__link--apple');
        await Promise.all([page.waitForURL(/^https:\/\/maps\.apple\.com\/directions\?source=/), apple.tap()]);
        expect(page.url()).toContain('destination=43.3186,11.3317');
        expect(errors).toEqual([]);
        await context.close();
      }
    });

    test('the sticky bar: shown after scrolling, slim, Menu opens the menu, Back to top focuses the first heading', async ({ browser }, info) => {
      const { context, page, errors } = await open(browser, info, '/gather/b547_house', { width });
      const bar = page.locator('[data-sticky-bar]');
      await expect(bar).toBeHidden();
      const before = await page.locator('main').evaluate((m) => m.getBoundingClientRect().top + window.scrollY);
      await page.evaluate(() => window.scrollTo(0, 1600));
      await expect(bar).toBeVisible();
      // Fixed: showing it moved nothing on the page.
      const after = await page.locator('main').evaluate((m) => m.getBoundingClientRect().top + window.scrollY);
      expect(after).toBe(before);
      const height = await bar.evaluate((b) => b.getBoundingClientRect().height);
      if (width < 768) expect(height).toBeLessThanOrEqual(44);
      else expect(height).toBeLessThanOrEqual(48);
      await expect(bar.locator('.region--sticky_bar')).toContainText('Casa Ulivo');
      await expectNoAxeViolations(page, `sticky bar at ${width}`);

      // A field the bar would cover is scrolled clear when it takes focus.
      const covered = await page.evaluate(() => {
        const link = [...document.querySelectorAll('main a[data-lightbox-item]')][10];
        window.scrollBy({ top: link.getBoundingClientRect().top - 10, behavior: 'instant' });
        link.focus();
        const barBottom = document.querySelector('[data-sticky-bar]').getBoundingClientRect().bottom;
        return link.getBoundingClientRect().top - barBottom;
      });
      expect(covered).toBeGreaterThanOrEqual(0);

      const menu = bar.locator('.sticky-bar__menu');
      await menu.click();
      await expect(menu).toHaveAttribute('aria-expanded', 'true');
      await expect(bar.locator('#sticky-bar-menu')).toBeVisible();
      // The panel follows its button: the next Tab is its first link.
      await page.keyboard.press('Tab');
      await expect(bar.locator('#sticky-bar-menu a').first()).toBeFocused();
      await page.keyboard.press('Escape');
      await expect(menu).toHaveAttribute('aria-expanded', 'false');
      await expect(menu).toBeFocused();

      await bar.locator('.sticky-bar__top').click();
      // The page's first heading (a gather page's title is an h2).
      await expect(page.locator('main :is(h1, h2, h3)').first()).toBeFocused();
      await expect.poll(() => page.evaluate(() => window.scrollY)).toBe(0);
      await expect(bar).toBeHidden();
      expect(errors).toEqual([]);
      await context.close();
    });
  });
}

test('back to top with reduced motion jumps, without a smooth scroll', async ({ browser }, info) => {
  const { context, page } = await open(browser, info, '/gather/b547_house', { width: 390, reducedMotion: 'reduce' });
  await page.evaluate(() => window.scrollTo(0, 1600));
  await expect(page.locator('[data-sticky-bar]')).toBeVisible();
  await page.locator('.sticky-bar__top').click();
  // No smooth scroll: at the top at once.
  expect(await page.evaluate(() => window.scrollY)).toBe(0);
  await context.close();
});

test('a bar that grows scrolls the focused field it would cover clear of it', async ({ browser }, info) => {
  // Just below the narrow breakpoint the bar is 44 px. A field the test
  // adds is focused 6 px under it; then the bar grows (as it does crossing
  // the breakpoint, to 48 px, or with larger text; 60 px here, with nothing
  // else on the page moving) and the field must be scrolled clear.
  const { context, page } = await open(browser, info, '/gather/b547_house', { width: 760 });
  await page.evaluate(() => window.scrollTo(0, 1600));
  const inner = page.locator('[data-sticky-bar] .sticky-bar__inner');
  await expect(inner).toBeVisible();
  expect(await inner.evaluate((el) => el.getBoundingClientRect().height)).toBe(44);
  await page.evaluate(() => {
    const field = document.createElement('input');
    field.id = 'b547-grow-field';
    field.setAttribute('aria-label', 'Test field');
    // Room below it, so it can be scrolled to just under the bar.
    field.style.marginBlockEnd = '200vh';
    document.querySelector('main').append(field);
    const bottom = document.querySelector('[data-sticky-bar] .sticky-bar__inner').getBoundingClientRect().bottom;
    window.scrollBy({ top: field.getBoundingClientRect().top - bottom - 6, behavior: 'instant' });
    field.focus({ preventScroll: true });
  });
  const gap = () => page.evaluate(() =>
    document.getElementById('b547-grow-field').getBoundingClientRect().top
      - document.querySelector('[data-sticky-bar] .sticky-bar__inner').getBoundingClientRect().bottom);
  // Clear of the bar, but within the 16 px it is about to grow by.
  const before = await gap();
  expect(before).toBeGreaterThanOrEqual(0);
  expect(before).toBeLessThan(16);
  await inner.evaluate((el) => el.style.setProperty('block-size', '60px', 'important'));
  await expect.poll(gap).toBeGreaterThanOrEqual(0);
  await expect(page.locator('#b547-grow-field')).toBeFocused();
  await context.close();
});
