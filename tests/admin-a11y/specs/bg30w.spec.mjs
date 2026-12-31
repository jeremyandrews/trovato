// BG30w: what opens over a component is drawn above it (docs/design/display.md,
// "Maps"). Leaflet numbers a map's layers and controls up to 1000, so a map
// that starts no stacking context of its own puts them over every menu of the
// page with a smaller number. The page is test_plugin_api's /tpa/map, a map
// that is not beside a list, in the stock theme; the tile server is answered
// by the test (map-helpers.mjs). Checked in Chromium (the `light` project) and
// WebKit (`npm run test:webkit`).
import { test, expect } from '@playwright/test';
import { expectNoAxeViolations, open } from './map-helpers.mjs';
import { setStickyBar } from './sticky-bar-setting.mjs';

const MAP = '/tpa/map';
const ROUTES = '/tpa/map?routes';

test.beforeEach(async ({}, info) => {
  test.skip(!['light', 'webkit'].includes(info.project.name), 'checked in Chromium (light) and WebKit');
});

/** The page's map, drawn and at rest. */
async function drawn(page) {
  const map = page.locator('[data-behaviour="map"]').first();
  await map.scrollIntoViewIfNeeded();
  await expect(map).toHaveClass(/map--drawn/);
  await expect(map.locator('.map__marker').first()).toBeVisible();
  await expect(map.locator('.leaflet-tile-loaded').first()).toBeAttached();
  await expect(map.locator('.leaflet-zoom-anim, .leaflet-pan-anim')).toHaveCount(0);
  return map;
}

/**
 * Tiles, and all else Leaflet draws only to be looked at, take no pointer
 * events, so `elementFromPoint` passes through a tile painted over a link.
 * With every part taking them, it answers with what is painted on top.
 */
const seeWhatIsPainted = (page) =>
  page.evaluate(() => {
    const sheet = new CSSStyleSheet();
    sheet.replaceSync('.map__canvas, .map__canvas * { pointer-events: auto !important; }');
    document.adoptedStyleSheets = [...document.adoptedStyleSheets, sheet];
  });

/**
 * The links of `menu` whose centre lies over `under` and in the window, and
 * for each what is on top there: '' when it is the menu's, else its class.
 */
const linksOver = (page, menu, under) =>
  page.evaluate(
    ([menuSelector, underSelector]) => {
      const panel = document.querySelector(menuSelector);
      const box = document.querySelector(underSelector).getBoundingClientRect();
      const found = [];
      for (const link of panel.querySelectorAll('a')) {
        const { x, y, width, height } = link.getBoundingClientRect();
        const [cx, cy] = [x + width / 2, y + height / 2];
        if (cx < box.left || cx > box.right || cy < box.top || cy > box.bottom || cy > innerHeight) continue;
        const top = document.elementFromPoint(cx, cy);
        found.push({ link: link.textContent.trim(), coveredBy: panel.contains(top) ? '' : top?.getAttribute('class') || top?.tagName || 'nothing' });
      }
      return found;
    },
    [menu, under],
  );

/** At least `least` links of `menu` lie over `under`, each on top there. */
async function expectMenuOnTop(page, menu, under, least) {
  const links = await linksOver(page, menu, under);
  expect(links.length, `links of ${menu} over ${under}`).toBeGreaterThanOrEqual(least);
  expect(links.filter((l) => l.coveredBy), `links of ${menu} covered by ${under}`).toEqual([]);
}

/**
 * A theme's header menu: a panel of links that opens over what follows the
 * header, with the small z-index a theme gives one. The stock theme's own
 * header menu opens in the flow and pushes the page down instead, so it
 * reaches nothing. The panel stands where its button would be, just above
 * `under`.
 */
async function openThemeMenu(page, under, zIndex) {
  await page.evaluate(
    ([selector, z]) => {
      const target = document.querySelector(selector);
      target.scrollIntoView({ block: 'center', behavior: 'instant' });
      const box = target.getBoundingClientRect();
      const nav = document.createElement('nav');
      nav.id = 'theme-menu';
      nav.setAttribute('aria-label', 'Theme menu');
      nav.innerHTML = Array.from({ length: 8 }, (_, n) => `<a href="#menu-${n}">Page ${n + 1} of the site</a>`).join('');
      Object.assign(nav.style, {
        position: 'absolute',
        zIndex: z,
        top: `${box.top + scrollY - 40}px`,
        left: `${box.left + scrollX}px`,
        width: `${Math.min(256, box.width)}px`,
        background: '#fff',
      });
      // In the header, so before the content in the document, as a theme's is.
      document.body.prepend(nav);
      for (const a of nav.querySelectorAll('a')) Object.assign(a.style, { display: 'block', padding: '10px', color: '#111827' });
    },
    [under, String(zIndex)],
  );
}

test('a header menu open over a map is above its tiles, pins and buttons, and is tapped', async ({ browser }, info) => {
  const { context, page } = await open(browser, info, MAP, { width: 390, hasTouch: true });
  await drawn(page);
  await openThemeMenu(page, '.map__canvas', 30);
  // What a tap reaches, then what is seen.
  await expectMenuOnTop(page, '#theme-menu', '.map__canvas', 5);
  await seeWhatIsPainted(page);
  await expectMenuOnTop(page, '#theme-menu', '.map__canvas', 5);
  await page.locator('#theme-menu a').nth(5).tap();
  await expect(page).toHaveURL(/#menu-5$/);
  await context.close();
});

test.describe('with the sticky bar on', () => {
  test.beforeAll(async ({ browser }, info) => {
    if (['light', 'webkit'].includes(info.project.name)) await setStickyBar(browser, info, true);
  });
  test.afterAll(async ({ browser }, info) => {
    if (['light', 'webkit'].includes(info.project.name)) await setStickyBar(browser, info, false);
  });

  for (const width of [390, 1440]) {
    test(`at ${width} the bar and its open menu are above a map`, async ({ browser }, info) => {
      const { context, page } = await open(browser, info, MAP, { width });
      await drawn(page);
      // Room below, so the map can be scrolled under the bar in any window.
      await page.evaluate(() => {
        document.body.style.paddingBottom = '1000px';
        const { top } = document.querySelector('.map__canvas').getBoundingClientRect();
        window.scrollBy({ top: top + 20, behavior: 'instant' });
      });
      const menu = page.locator('.sticky-bar__menu');
      await expect(menu).toBeVisible();
      await seeWhatIsPainted(page);
      const onTop = () =>
        page.evaluate(() => {
          const bar = document.querySelector('.sticky-bar__inner').getBoundingClientRect();
          const map = document.querySelector('.map__canvas').getBoundingClientRect();
          const top = document.elementFromPoint(map.left + map.width / 2, bar.bottom - 4);
          return { over: map.top < bar.top && map.bottom > bar.bottom, bar: top.closest('[data-sticky-bar]') !== null };
        });
      expect(await onTop(), 'the bar itself').toEqual({ over: true, bar: true });
      await menu.click();
      await expect(page.locator('#sticky-bar-menu')).toBeVisible();
      await expectMenuOnTop(page, '#sticky-bar-menu', '.map__canvas', 1);
      await context.close();
    });
  }
});

test('inside the map the order is as it was: pins, the time, the popup, the buttons and the credit', async ({ browser }, info) => {
  const { context, page, errors } = await open(browser, info, ROUTES, { width: 1440 });
  const map = await drawn(page);
  await seeWhatIsPainted(page);
  /** Whether the middle of the first visible `selector` is its own. */
  const onTop = (selector) =>
    page.evaluate((s) => {
      const all = [...document.querySelectorAll(`.map__canvas ${s}`)];
      return all.length > 0 && all.every((el) => {
        const { x, y, width, height } = el.getBoundingClientRect();
        return el.contains(document.elementFromPoint(x + width / 2, y + height / 2));
      });
    }, selector);
  for (const part of ['.leaflet-control-zoom-in', '.leaflet-control-zoom-out', '.leaflet-control-attribution', '.map__marker']) {
    expect(await onTop(part), part).toBe(true);
  }
  const volterra = map.locator('.map__marker').filter({ hasText: 'Volterra' });
  // Focused, not pointed at: a mouse on the pin opens the popup, which says
  // the time instead of the label.
  await page.keyboard.press('Shift');
  await volterra.focus();
  await expect(map.locator('.map__route')).toHaveText('About 45 min by car');
  expect(await onTop('.map__route'), 'the time').toBe(true);
  await volterra.click();
  await expect(map.locator('.leaflet-popup')).toBeVisible();
  await expect(map.locator('.leaflet-zoom-anim, .leaflet-pan-anim')).toHaveCount(0);
  await expect.poll(() => onTop('.leaflet-popup-content')).toBe(true);
  expect(await onTop('.leaflet-popup-close-button'), 'the popup is closed with its button').toBe(true);
  expect(await onTop('.leaflet-control-zoom-in'), 'zoom in beside the popup').toBe(true);
  expect(errors).toEqual([]);
  await expectNoAxeViolations(page, 'a map with its popup open');
  await context.close();
});

// The same fault without a map: components that number their own layers, here
// from 0 to 1, against a menu whose number is no larger.
for (const [name, sheet, selector, markup] of [
  [
    'an overlay lens layout',
    '/static/css/base.css',
    '.lens-layout--overlay',
    '<div class="lens"><div class="lens-layout lens-layout--overlay"><div class="lens-region lens-region--media"></div><div class="lens-region lens-region--body"><p>Text over an image</p></div></div></div>',
  ],
  [
    'a standard hero',
    '/static/css/page-builder.css',
    '.pb-hero--standard',
    '<section class="pb-hero pb-hero--standard"><div class="pb-hero__content"><p>Text over an image</p></div></section>',
  ],
]) {
  test(`a menu open over ${name} is above it`, async ({ browser }, info) => {
    const { context, page } = await open(browser, info, MAP, { width: 390 });
    await page.addStyleTag({ url: sheet });
    await page.evaluate((html) => {
      document.querySelector('main').insertAdjacentHTML('afterbegin', html);
      // By script: the page's policy refuses a style attribute in markup.
      document.querySelector('main p').style.height = '420px';
    }, markup);
    await openThemeMenu(page, selector, 1);
    await expectMenuOnTop(page, '#theme-menu', selector, 5);
    await context.close();
  });
}
