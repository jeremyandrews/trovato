// B626: the section menu tile (docs/design/themes.md, "The sticky bar") in a
// browser, over the pages scripts/seed-b626.sh writes: a coast path guide in
// eight sections (`/b626/coast-path`) with a section menu in the sticky bar
// and a second one, two levels deep, in the second sidebar; a garden note
// (`/b626/garden`) with a two level menu in Content top only; and a harbour
// walk in four sections (`/b626/harbour`) with a menu in the sticky bar alone.
//
// Each check runs at 390 and 1440 pixels wide, in Chromium (the `light`
// project) and in WebKit (the `webkit` project, `npm run test:webkit`). The
// sticky bar is turned on through the customise screen first, as a site
// builder would, and off again for the last checks, which read the menu
// with no bar.
import { test, expect } from '@playwright/test';
import AxeBuilder from '@axe-core/playwright';

const TAGS = ['wcag2a', 'wcag2aa', 'wcag21a', 'wcag21aa', 'wcag22a', 'wcag22aa'];
const WIDTHS = [390, 1440];
const GUIDE = '/b626/coast-path';
const GARDEN = '/b626/garden';
const HARBOUR = '/b626/harbour';
const SECTIONS = [
  'before-you-set-out',
  'getting-there',
  'the-first-day',
  'tides-and-timing',
  'where-to-sleep',
  'food-along-the-way',
  'wildlife',
  'coming-home',
];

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
    viewport: { width, height: width < 768 ? 844 : 900 },
    ...options,
  });
  const page = await context.newPage();
  if (blockScripts) await page.route(/\.m?js(\?|$)/, (route) => route.abort());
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
  if ((await box.isChecked()) !== on) {
    await box.setChecked(on);
    await Promise.all([
      page.waitForURL(/said=saved/),
      page.locator('button[name="op"][value^="save"]').first().click(),
    ]);
  }
  await page.goto('/admin/appearance/customise?theme=stock');
  await expect(page.locator('#customise-sticky-bar')).toBeChecked({ checked: on });
  await context.close();
}

const bar = (page) => page.locator('[data-sticky-bar]');
const barMenu = (page) => bar(page).locator('[data-section-menu]');
const pageMenu = (page) => page.locator('#tile-b626_contents [data-section-menu]');

/** The `href`s of every section menu link marked as the one being read, by menu. */
const markedLinks = (page) =>
  page.evaluate(() =>
    [...document.querySelectorAll('[data-section-menu]')].map((menu) =>
      [...menu.querySelectorAll('a[aria-current="true"]')].map((a) => a.getAttribute('href')),
    ),
  );

/** The bar's bottom edge, 0 when it is hidden. */
const barBottom = (page) =>
  page.evaluate(() => {
    const inner = document.querySelector('[data-sticky-bar]:not([hidden]) .sticky-bar__inner');
    return inner ? inner.getBoundingClientRect().bottom : 0;
  });

/** Scroll so the heading `id` sits `offset` px below the line `line` (window coordinates). */
async function scrollHeadingTo(page, id, line, offset) {
  await page.evaluate(
    ({ id, line, offset }) => {
      const heading = document.getElementById(id);
      window.scrollBy({ top: heading.getBoundingClientRect().top - line - offset, behavior: 'instant' });
    },
    { id, line, offset },
  );
}

/** Wait for the page to stop scrolling: two frames apart with no change. */
async function settled(page) {
  await expect
    .poll(
      () =>
        page.evaluate(async () => {
          const frame = () => new Promise((resolve) => requestAnimationFrame(resolve));
          const before = window.scrollY;
          for (let i = 0; i < 6; i += 1) await frame();
          return window.scrollY === before;
        }),
      { timeout: 10_000 },
    )
    .toBe(true);
}

test.describe('with the sticky bar on', () => {
  test.beforeAll(async ({ browser }, info) => {
    if (!['light', 'webkit'].includes(info.project.name)) return;
    await setStickyBar(browser, info, true);
  });

  for (const width of WIDTHS) {
    test.describe(`at ${width}`, () => {
      test('in the bar: one line that scrolls sideways, Menu and Back to top in view, axe clean', async ({ browser }, info) => {
        const { context, page, errors } = await open(browser, info, GUIDE, { width });
        await expect(bar(page)).toBeHidden();
        await scrollHeadingTo(page, 'where-to-sleep', 0, 200);
        await expect(bar(page)).toBeVisible();
        await expect(barMenu(page)).toBeVisible();
        await expect(barMenu(page).locator('a')).toHaveCount(SECTIONS.length);
        const box = await bar(page).locator('.sticky-bar__inner').boundingBox();
        expect(box.height).toBe(width < 768 ? 44 : 48);
        // One line: every link on the same row.
        const tops = await barMenu(page).locator('a').evaluateAll((links) => [...new Set(links.map((a) => Math.round(a.getBoundingClientRect().top)))]);
        expect(tops).toHaveLength(1);
        // Menu and Back to top stay whole inside the window.
        for (const button of ['.sticky-bar__menu', '.sticky-bar__top']) {
          const b = await bar(page).locator(button).boundingBox();
          expect(b.x, button).toBeGreaterThanOrEqual(0);
          expect(b.x + b.width, button).toBeLessThanOrEqual(width);
        }
        const overflow = await barMenu(page).locator('.section-menu__list').evaluate((list) => ({
          scrolls: getComputedStyle(list).overflowX,
          wider: list.scrollWidth > list.clientWidth,
        }));
        expect(overflow.scrolls).toBe('auto');
        // Eight sections do not fit at 390 px; the line scrolls instead of wrapping.
        if (width < 768) expect(overflow.wider).toBe(true);
        // No sideways scroll of the page itself.
        expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBeLessThanOrEqual(width);
        await expectNoAxeViolations(page, `the bar mid page at ${width}`);
        expect(errors).toEqual([]);
        await context.close();
      });

      test('the section whose heading passed under the bar is marked, in both menus, by more than colour', async ({ browser }, info) => {
        const { context, page, errors } = await open(browser, info, GUIDE, { width });
        await scrollHeadingTo(page, 'the-first-day', 0, 300);
        await expect(bar(page)).toBeVisible();
        const line = await barBottom(page);
        expect(line).toBe(width < 768 ? 44 : 48);

        // The fourth heading just below the bar's line: the third is being read.
        await scrollHeadingTo(page, 'tides-and-timing', line, 40);
        await expect.poll(() => markedLinks(page)).toEqual([['#the-first-day'], ['#the-first-day']]);
        // Now just under it: the fourth.
        await scrollHeadingTo(page, 'tides-and-timing', line, -4);
        await expect.poll(() => markedLinks(page)).toEqual([['#tides-and-timing'], ['#tides-and-timing']]);
        const look = await pageMenu(page).locator('a[aria-current="true"]').evaluate((a) => {
          const s = getComputedStyle(a);
          return { weight: Number(s.fontWeight), line: s.textDecorationLine };
        });
        expect(look.weight).toBeGreaterThanOrEqual(700);
        expect(look.line).toContain('underline');
        const plain = await pageMenu(page).locator('a:not([aria-current])').first().evaluate((a) => Number(getComputedStyle(a).fontWeight));
        expect(plain).toBeLessThan(700);

        // Inside a third level section the page menu marks it, and the bar,
        // which lists second level headings only, marks the one it is under.
        await scrollHeadingTo(page, 'by-train', line, -4);
        await expect.poll(() => markedLinks(page)).toEqual([['#getting-there'], ['#by-train']]);

        // At the end of the page the last section is marked, however short.
        await page.evaluate(() => window.scrollTo({ top: document.documentElement.scrollHeight, behavior: 'instant' }));
        await expect.poll(() => markedLinks(page)).toEqual([['#coming-home'], ['#coming-home']]);
        await expectNoAxeViolations(page, `a later section marked at ${width}`);
        expect(errors).toEqual([]);
        await context.close();
      });

      test('choosing a link marks it at once with no flicker, focuses its heading clear of the bar', async ({ browser }, info) => {
        const { context, page, errors } = await open(browser, info, GUIDE, { width });
        await scrollHeadingTo(page, 'getting-there', 0, 100);
        await expect(bar(page)).toBeVisible();
        // Every change to the marked link, from here on.
        await page.evaluate(() => {
          window.__marks = [];
          new MutationObserver((records) => {
            for (const r of records) {
              if (r.target.getAttribute('aria-current') === 'true') window.__marks.push(r.target.getAttribute('href'));
            }
          }).observe(document, { subtree: true, attributes: true, attributeFilter: ['aria-current'] });
        });
        const link = barMenu(page).locator('a[href="#wildlife"]');
        // The mark is set in the same task as the click.
        const markedAtOnce = await link.evaluate((a) => {
          a.click();
          return a.getAttribute('aria-current');
        });
        expect(markedAtOnce).toBe('true');
        await settled(page);
        const marks = await page.evaluate(() => window.__marks);
        // Both menus marked #wildlife, and nothing in between.
        expect(new Set(marks)).toEqual(new Set(['#wildlife']));
        await expect(page.locator('#wildlife')).toBeFocused();
        expect(page.url()).toMatch(/#wildlife$/);
        const gap = await page.evaluate(() => {
          const bottom = document.querySelector('[data-sticky-bar] .sticky-bar__inner').getBoundingClientRect().bottom;
          return document.getElementById('wildlife').getBoundingClientRect().top - bottom;
        });
        expect(gap).toBeGreaterThanOrEqual(0);
        expect(gap).toBeLessThan(24);
        expect(await markedLinks(page)).toEqual([['#wildlife'], ['#wildlife']]);
        // The bar's copy of the marked link is in view inside the bar.
        const inView = await barMenu(page).locator('a[aria-current="true"]').evaluate((a) => {
          const list = a.closest('.section-menu__list').getBoundingClientRect();
          const box = a.getBoundingClientRect();
          return box.left >= list.left - 1 && box.right <= list.right + 1;
        });
        expect(inView).toBe(true);
        expect(errors).toEqual([]);
        await context.close();
      });

      test('a link in the page menu marks the bar too, and the bar line moves without moving the page', async ({ browser }, info) => {
        const { context, page, errors } = await open(browser, info, GUIDE, { width });
        await pageMenu(page).locator('a[href="#coming-home"]').click();
        await settled(page);
        await expect(page.locator('#coming-home')).toBeFocused();
        expect(await markedLinks(page)).toEqual([['#coming-home'], ['#coming-home']]);
        const where = await page.evaluate(() => {
          const list = document.querySelector('[data-sticky-bar] .section-menu__list');
          const a = list.querySelector('a[aria-current="true"]');
          return {
            y: window.scrollY,
            inView: a.getBoundingClientRect().right <= list.getBoundingClientRect().right + 1 && a.getBoundingClientRect().left >= list.getBoundingClientRect().left - 1,
            scrolled: list.scrollLeft !== 0 || list.scrollWidth <= list.clientWidth,
          };
        });
        expect(where.inView).toBe(true);
        expect(where.scrolled).toBe(true);
        await page.waitForTimeout(300);
        expect(await page.evaluate(() => window.scrollY)).toBe(where.y);
        expect(errors).toEqual([]);
        await context.close();
      });

      test('a scroll the visitor stops on the way marks the section where the page stops', async ({ browser }, info) => {
        const { context, page } = await open(browser, info, GUIDE, { width });
        await scrollHeadingTo(page, 'getting-there', 0, 100);
        await expect(bar(page)).toBeVisible();
        const start = await page.evaluate(() => window.scrollY);
        const end = await page.evaluate(() => document.documentElement.scrollHeight - window.innerHeight);
        await barMenu(page).locator('a[href="#coming-home"]').click();
        // Once the smooth scroll is seen under way, a frame at a time, the
        // visitor takes it over with the keyboard, which stops it where it is
        // and scrolls a line back.
        const under = await page.evaluate(
          ({ start, end }) =>
            new Promise((resolve) => {
              const look = () => {
                const y = window.scrollY;
                if (y > start + 20 && y < end - 200) resolve(y);
                else if (y >= end - 200) resolve(null);
                else requestAnimationFrame(look);
              };
              requestAnimationFrame(look);
            }),
          { start, end },
        );
        expect(under, 'the scroll was seen part way').not.toBeNull();
        await page.keyboard.press('ArrowUp');
        await settled(page);
        // It stopped short of where it was going.
        expect(await page.evaluate(() => window.scrollY)).toBeLessThan(end - 100);
        // What each menu should mark where the page stopped: its own last link
        // whose heading has passed the line (the bar lists second level
        // headings only, the page menu third level ones too).
        const expected = await page.evaluate(() => {
          const line = document.querySelector('[data-sticky-bar]:not([hidden]) .sticky-bar__inner')?.getBoundingClientRect().bottom ?? 0;
          return [...document.querySelectorAll('[data-section-menu]')].map((menu) => {
            let found = [];
            for (const a of menu.querySelectorAll('a')) {
              if (document.getElementById(a.hash.slice(1)).getBoundingClientRect().top <= line + 10) found = [a.getAttribute('href')];
            }
            return found;
          });
        });
        expect(expected[0]).not.toEqual(['#coming-home']);
        await expect.poll(() => markedLinks(page)).toEqual(expected);
        await context.close();
      });
    });
  }

  for (const width of WIDTHS) {
    test(`with reduced motion a link jumps, without a smooth scroll, at ${width}`, async ({ browser }, info) => {
      const { context, page } = await open(browser, info, GUIDE, { width, reducedMotion: 'reduce' });
      const height = width < 768 ? 44 : 48;
      const jumped = await pageMenu(page).locator('a[href="#wildlife"]').evaluate((a) => {
        a.click();
        const heading = document.getElementById('wildlife').getBoundingClientRect().top;
        return { y: window.scrollY, heading };
      });
      expect(jumped.y).toBeGreaterThan(0);
      // At once: the heading is already where the scroll ends, clear of the bar.
      expect(jumped.heading).toBeGreaterThanOrEqual(height);
      expect(jumped.heading).toBeLessThan(height + 24);
      await expect(page.locator('#wildlife')).toBeFocused();
      await context.close();
    });
  }

  for (const width of WIDTHS) {
    test(`a bar that narrows keeps its marked link in view, at ${width}`, async ({ browser }, info) => {
      const { context, page, errors } = await open(browser, info, GUIDE, { width });
      await scrollHeadingTo(page, 'getting-there', 0, 100);
      await expect(bar(page)).toBeVisible();
      const line = await barBottom(page);
      await scrollHeadingTo(page, 'tides-and-timing', line, -4);
      await expect.poll(() => markedLinks(page)).toEqual([['#tides-and-timing'], ['#tides-and-timing']]);
      // The window narrows: the bar's line gets narrower with no change to
      // the section being read. A real resize also reflows the page, which
      // moves the headings and so the mark, so here the line alone narrows,
      // to less than the links before the marked one, and the window is told.
      const inView = () =>
        barMenu(page).locator('a[aria-current="true"]').evaluate((a) => {
          const frame = a.closest('.section-menu__list').getBoundingClientRect();
          const box = a.getBoundingClientRect();
          return box.left >= frame.left - 1 && box.right <= frame.right + 1;
        });
      await barMenu(page).locator('.section-menu__list').evaluate((list) => {
        list.scrollLeft = 0;
        const marked = list.querySelector('a[aria-current="true"]');
        list.style.maxWidth = `${Math.max(80, marked.getBoundingClientRect().left - list.getBoundingClientRect().left - 20)}px`;
      });
      expect(await inView(), 'the narrowed line hides the marked link').toBe(false);
      await page.evaluate(() => window.dispatchEvent(new Event('resize')));
      await expect.poll(inView).toBe(true);
      expect(await markedLinks(page)).toEqual([['#tides-and-timing'], ['#tides-and-timing']]);
      expect(errors).toEqual([]);
      await context.close();
    });
  }

  test('a page opened at a section puts it clear of the bar and marks it', async ({ browser }, info) => {
    const { context, page } = await open(browser, info, `${GUIDE}#food-along-the-way`, { width: 1440 });
    await settled(page);
    await expect.poll(() => markedLinks(page)).toEqual([['#food-along-the-way'], ['#food-along-the-way']]);
    const gap = await page.evaluate(() => document.getElementById('food-along-the-way').getBoundingClientRect().top - 48);
    expect(gap).toBeGreaterThanOrEqual(0);
    await context.close();
  });

  for (const width of WIDTHS) {
    test(`without script the menu is a plain list of links that work, at ${width}`, async ({ browser }, info) => {
      const { context, page } = await open(browser, info, GUIDE, { width, blockScripts: true });
      // No bar without script; the page's own menu is a list of links.
      await expect(bar(page)).toBeHidden();
      await expect(pageMenu(page).locator('li > a')).toHaveCount(11);
      expect(await page.locator('[data-section-menu] a[aria-current]').count()).toBe(0);
      await pageMenu(page).locator('a[href="#where-to-sleep"]').click();
      await expect(page).toHaveURL(/#where-to-sleep$/);
      // The theme scrolls smoothly to an anchor; wait for it to arrive.
      await settled(page);
      const top = await page.evaluate(() => document.getElementById('where-to-sleep').getBoundingClientRect().top);
      expect(Math.abs(top)).toBeLessThan(4);
      await context.close();
    });

    test(`without script a menu placed only in the bar is a list of links in the page, at ${width}`, async ({ browser }, info) => {
      const { context, page } = await open(browser, info, HARBOUR, { width, javaScriptEnabled: false });
      await expect(bar(page)).toBeHidden();
      const menu = page.locator('.sticky-bar-noscript [data-section-menu]');
      await expect(menu).toBeVisible();
      await expect(menu.locator('li > a')).toHaveText(['The quay', 'The lighthouse', 'The fish market', 'The old ropewalk']);
      await expect(menu.locator('a[aria-current]')).toHaveCount(0);
      // From the keyboard: Tab reaches the link, Enter follows it.
      await menu.locator('a[href="#the-fish-market"]').focus();
      await expect(menu.locator('a[href="#the-fish-market"]')).toBeFocused();
      await page.keyboard.press('Enter');
      await expect(page).toHaveURL(/#the-fish-market$/);
      await expect.poll(async () => Math.abs((await page.locator('#the-fish-market').boundingBox()).y)).toBeLessThan(4);
      await context.close();
    });

    test(`with script a menu placed only in the bar is drawn once, in the bar, at ${width}`, async ({ browser }, info) => {
      const { context, page, errors } = await open(browser, info, HARBOUR, { width });
      await expect(page.locator('[data-section-menu]')).toHaveCount(1);
      await expect(page.locator('.sticky-bar-noscript')).toHaveCount(0);
      await scrollHeadingTo(page, 'the-quay', 0, 100);
      await expect(bar(page)).toBeVisible();
      const line = await barBottom(page);
      await scrollHeadingTo(page, 'the-fish-market', line, -4);
      await expect.poll(() => markedLinks(page)).toEqual([['#the-fish-market']]);
      await expectNoAxeViolations(page, `the harbour bar at ${width}`);
      expect(errors).toEqual([]);
      await context.close();
    });

    test(`a menu placed in the page lists two levels and is axe clean, at ${width}`, async ({ browser }, info) => {
      const { context, page, errors } = await open(browser, info, GARDEN, { width });
      const menu = page.locator('#tile-b626_garden [data-section-menu]');
      await expect(menu).toBeVisible();
      await expect(menu.locator('a')).toHaveText(['Spring', 'Under cover', 'Summer', 'Autumn', 'Storing the harvest', 'Winter']);
      await expect(menu.locator('.section-menu__item--h3')).toHaveCount(2);
      await expectNoAxeViolations(page, `the menu in the page at ${width}`);
      await menu.locator('a[href="#autumn"]').click();
      await settled(page);
      await expect(page.locator('#autumn')).toBeFocused();
      await expect(menu.locator('a[aria-current="true"]')).toHaveAttribute('href', '#autumn');
      await expectNoAxeViolations(page, `the menu in the page with a section marked at ${width}`);
      expect(errors).toEqual([]);
      await context.close();
    });
  }
});

test.describe('with the sticky bar off', () => {
  test.beforeAll(async ({ browser }, info) => {
    if (!['light', 'webkit'].includes(info.project.name)) return;
    await setStickyBar(browser, info, false);
  });

  for (const width of WIDTHS) {
    test(`the line is the top of the window, at ${width}`, async ({ browser }, info) => {
      const { context, page, errors } = await open(browser, info, GARDEN, { width });
      await expect(bar(page)).toHaveCount(0);
      const menu = page.locator('#tile-b626_garden [data-section-menu]');
      await scrollHeadingTo(page, 'summer', 0, 30);
      await expect(menu.locator('a[aria-current="true"]')).toHaveAttribute('href', '#under-cover');
      await scrollHeadingTo(page, 'summer', 0, -2);
      await expect(menu.locator('a[aria-current="true"]')).toHaveAttribute('href', '#summer');
      await menu.locator('a[href="#winter"]').click();
      await settled(page);
      await expect(page.locator('#winter')).toBeFocused();
      const top = await page.evaluate(() => document.getElementById('winter').getBoundingClientRect().top);
      expect(top).toBeGreaterThanOrEqual(0);
      expect(errors).toEqual([]);
      await context.close();
    });
  }
});
