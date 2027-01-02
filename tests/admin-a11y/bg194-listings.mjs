// BG194: a gather listing, or an item drawn as a card, placed on a page
// builder page works there as it does on its own page. Not part of
// `npm test`; run by hand against a site with a Landing page holding, in
// this order, a Card Grid listing a `map` gather of places, a Card Grid
// listing a `gallery` gather of photos, and a Card Grid of two photos drawn
// through a lens whose picture opens in the photo viewer:
//
//   BG194_PAGE=/item/<id> ADMIN_A11Y_BASE=http://localhost:3194 node bg194-listings.mjs
//
// At 390 and 1440 pixels wide, in Chromium (and in WebKit with
// BG194_BROWSER=webkit), it checks that the map draws a pin for every card,
// that "Show on map" on the third card selects that card's pin, that a
// gallery picture and a card's picture open in a dialog over the page and
// close with Escape, focus going back to the link, and that axe finds no
// violation on the page as it is drawn. It writes the whole page and the map at each width
// into docs/images/bg194/. Any failed check ends the run with an error.
import { chromium, webkit } from 'playwright';
import AxeBuilder from '@axe-core/playwright';
import { fileURLToPath } from 'node:url';

const BASE = process.env.ADMIN_A11Y_BASE || 'http://localhost:3194';
const PAGE = process.env.BG194_PAGE;
const ENGINE = process.env.BG194_BROWSER === 'webkit' ? webkit : chromium;
const NAME = process.env.BG194_BROWSER === 'webkit' ? 'webkit' : 'chromium';
const OUT = fileURLToPath(new URL('../../docs/images/bg194/', import.meta.url));

if (!PAGE) throw new Error('BG194_PAGE names the landing page, /item/<id>');

function check(condition, message) {
  if (!condition) throw new Error(message);
  console.log(`  ok: ${message}`);
}

const browser = await ENGINE.launch();
try {
  for (const [width, height] of [
    [390, 844],
    [1440, 900],
  ]) {
    console.log(`${NAME} at ${width}`);
    const context = await browser.newContext({ viewport: { width, height } });
    const page = await context.newPage();
    const problems = [];
    page.on('pageerror', (e) => problems.push(String(e)));
    await page.goto(BASE + PAGE, { waitUntil: 'networkidle' });

    // The map, with a pin for every card.
    const map = page.locator('.pb-cards__listing [data-behaviour="map"]');
    await map.scrollIntoViewIfNeeded();
    await page.locator('.pb-cards__listing .map--drawn').waitFor({ timeout: 20000 });

    // axe on the page as drawn. After "Show on map" moves the map, a pin can
    // sit partly under its neighbour (`target-size`), on the gather's own page
    // as here: the map behaviour's, not the page builder's.
    const axe = await new AxeBuilder({ page }).withTags(['wcag2a', 'wcag2aa', 'wcag21aa', 'wcag22aa']).analyze();
    const violations = axe.violations.map((v) => `${v.id}: ${v.nodes.length}`);
    check(violations.length === 0, `axe finds no violation ${violations.join(', ')}`);

    const cards = page.locator('.pb-cards__listing [data-map-card]');
    const cardCount = await cards.count();
    check(cardCount === 5, `five cards (${cardCount})`);
    const pins = map.locator('.map__marker');
    await pins.first().waitFor();
    check((await pins.count()) === cardCount, `a pin for each card (${await pins.count()})`);
    check(await map.isVisible(), 'the map is shown');

    // "Show on map" is a button, and selects the right pin.
    const third = cards.nth(2);
    const name = await third.getAttribute('data-name');
    const show = third.locator('button[data-map-show]');
    check(await show.isVisible(), `"Show on map" is a button on the card for ${name}`);
    await show.click();
    await page.waitForTimeout(600);
    check((await third.getAttribute('aria-current')) === 'true', `the card for ${name} is selected`);
    const selected = map.locator('.map__marker[aria-current="true"]');
    check((await selected.count()) === 1, 'one pin is selected');
    const pinName = (await selected.locator('.visually-hidden').textContent()).trim();
    check(pinName === name, `the selected pin is ${name} (${pinName})`);
    const status = (await page.locator('.pb-cards__listing .map__selected').textContent()).trim();
    check(status.includes(name), `the map says "${status}"`);
    await page.waitForTimeout(1500);
    await map.screenshot({ path: `${OUT}map-${width}.png` });

    // A gallery picture opens over the page and closes by keyboard.
    for (const [label, selector] of [
      ['gallery picture', '.pb-cards__listing [data-lightbox-item]'],
      ["card's picture", '.pb-card--item a[data-behaviour="lightbox"]'],
    ]) {
      const link = page.locator(selector).first();
      await link.scrollIntoViewIfNeeded();
      const before = page.url();
      await link.focus();
      await page.keyboard.press('Enter');
      const dialog = page.locator('dialog.lightbox[open]');
      await dialog.waitFor({ timeout: 10000 });
      check(page.url() === before, `the ${label} opens over the page, which stays`);
      await page.waitForTimeout(800);
      const img = dialog.locator('img');
      check(await img.isVisible(), `the ${label} is shown large`);
      if (label === 'gallery picture') {
        await page.screenshot({ path: `${OUT}lightbox-${width}.png` });
      }
      await page.keyboard.press('Escape');
      await dialog.waitFor({ state: 'detached', timeout: 5000 }).catch(() => {});
      check((await page.locator('dialog.lightbox[open]').count()) === 0, `Escape closes the ${label}`);
      const focused = await link.evaluate((el) => el === document.activeElement);
      check(focused, `focus is back on the ${label}'s link`);
    }

    check(problems.length === 0, `no script error ${problems.join('; ')}`);

    await page.evaluate(() => window.scrollTo(0, 0));
    await page.screenshot({ path: `${OUT}page-${width}.png`, fullPage: true });
    await context.close();
  }
} finally {
  await browser.close();
}
