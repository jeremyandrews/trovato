// B478f: the interactive spreads (docs/design/display.md, section 4) in a
// browser: the carousel, gallery, accordion and tabs drawn over the photo
// stories scripts/seed-stories.sh writes, each operated by keyboard alone,
// the carousel by touch at 390 pixels wide as well, with script blocked and
// with reduced motion, and each page checked by axe (WCAG 2.2 A and AA).
//
// The behaviours are client side script (static/js/behaviours/*.js), so no
// Rust test reaches them; crates/kernel/tests/spread_test.rs checks the
// markup they start from. Only GET requests: nothing here is written, so the
// spec runs in the light project alone (the other modes would only repeat
// it).
import { test, expect } from '@playwright/test';
import AxeBuilder from '@axe-core/playwright';

const TAGS = ['wcag2a', 'wcag2aa', 'wcag21a', 'wcag21aa', 'wcag22a', 'wcag22aa'];
const STORIES = 14;

test.beforeEach(async ({}, info) => {
  test.skip(info.project.name !== 'light', 'the spreads are checked once, in the light mode');
});

async function expectNoAxeViolations(page, label) {
  const results = await new AxeBuilder({ page }).withTags(TAGS).analyze();
  const found = results.violations.map((v) => `${v.id}: ${v.nodes.map((n) => n.target.join(' ')).join(', ')}`);
  expect(found, `${label}: axe violations`).toEqual([]);
}

/** A page of its own, `options` for its context (viewport, touch, script);
 * `blockScripts` refuses every script the site serves. */
async function open(browser, info, path, { blockScripts = false, ...options } = {}) {
  const context = await browser.newContext({
    baseURL: info.project.use.baseURL,
    storageState: '.auth/admin.json',
    viewport: { width: 1440, height: 900 },
    ...options,
  });
  const page = await context.newPage();
  // Every script the site serves refused: the page as a visitor without
  // script sees it, while the test can still read it.
  if (blockScripts) await page.route(/\.m?js(\?|$)/, (route) => route.abort());
  const errors = [];
  page.on('pageerror', (e) => errors.push(e.message));
  const response = await page.goto(path, { waitUntil: 'networkidle' });
  expect(response.status(), path).toBe(200);
  return { context, page, errors };
}

/** The carousel's state: its count, its live region, and which real slide
 * (1 based, by its id) sits at the start of the track, or `clone` when a
 * clone does. */
async function carousel(page, root = '[data-spread="carousel"]') {
  return page.evaluate((selector) => {
    const box = document.querySelector(selector);
    const track = box.querySelector('.spread-carousel__track');
    const edge = track.getBoundingClientRect().left;
    let first = null;
    let distance = Infinity;
    for (const slide of track.children) {
      if (slide.hidden) continue;
      const d = Math.abs(slide.getBoundingClientRect().left - edge);
      if (d < distance) {
        distance = d;
        first = slide;
      }
    }
    const status = box.querySelector('[aria-live][aria-atomic]');
    return {
      count: box.querySelector('.spread-carousel__count')?.textContent ?? null,
      live: status?.textContent ?? null,
      politeness: status?.getAttribute('aria-live') ?? null,
      atStart: first?.dataset.clone ? 'clone' : Number(first?.id.split('-slide-')[1]),
      aligned: distance < 2,
      scrollLeft: track.scrollLeft,
    };
  }, root);
}

/** Wait until the carousel rests on a real slide, and return which. */
async function restingSlide(page, root) {
  let n = null;
  await expect.poll(async () => {
    const s = await carousel(page, root);
    n = s.aligned && Number.isInteger(s.atStart) ? s.atStart : null;
    return n;
  }, { timeout: 5000 }).not.toBeNull();
  return n;
}

/** Wait until the carousel has come to rest on real slide `n`. */
async function restsOn(page, n, root) {
  await expect.poll(async () => {
    const s = await carousel(page, root);
    return s.aligned ? s.atStart : null;
  }, { timeout: 5000 }).toBe(n);
}

/** Whether a synthetic touch gesture pans a scroller in this browser:
 * headless Chromium on Linux (CI) pans nothing for one, on any page, with
 * or without script. Asked of a plain scroller added for the purpose, so
 * the carousel's own handling plays no part in the answer. */
async function touchPans(page) {
  const box = await page.evaluate(() => {
    const probe = document.createElement('div');
    probe.id = 'touch-probe';
    probe.style.cssText = 'position:fixed;inset-block-start:0;inset-inline-start:0;inline-size:200px;block-size:100px;overflow-x:auto;z-index:2147483647;background:#fff';
    const inner = document.createElement('div');
    inner.style.cssText = 'inline-size:2000px;block-size:100px';
    probe.append(inner);
    document.body.append(probe);
    return { x: 100, y: 50 };
  });
  const client = await page.context().newCDPSession(page);
  await client.send('Input.synthesizeScrollGesture', {
    x: box.x, y: box.y, xDistance: -150, yDistance: 0, speed: 1200, gestureSourceType: 'touch',
  });
  await page.waitForTimeout(300);
  return page.evaluate(() => {
    const probe = document.getElementById('touch-probe');
    const moved = probe.scrollLeft > 0;
    probe.remove();
    return moved;
  });
}

/** A swipe across most of a slide: `direction` -1 moves the finger left
 * (onward on a left to right page). Most of a slide, because a synthetic
 * gesture may carry no fling, and scroll snap then returns a drag of under
 * half a slide to where it began. A touch gesture wherever touch pans
 * (`touchPans`), so the track must answer touch; where synthetic touch
 * pans nothing at all, the same drag as the compositor's own scroll
 * gesture, which still drives the row's scroll, its `scrollend` and the
 * loop's re-centre. */
async function swipe(page, direction, touch) {
  const box = await page.locator('.spread-carousel__track').boundingBox();
  const client = await page.context().newCDPSession(page);
  await client.send('Input.synthesizeScrollGesture', {
    x: Math.round(box.x + box.width / 2),
    y: Math.round(box.y + Math.min(box.height / 2, 120)),
    xDistance: Math.round(direction * box.width * 0.75),
    yDistance: 0,
    speed: 1200,
    ...(touch ? { gestureSourceType: 'touch' } : {}),
  });
}

test.describe('carousel', () => {
  test('keyboard alone: the buttons and the arrow keys wrap both ways, the count names the real slide', async ({ browser }, info) => {
    const { context, page, errors } = await open(browser, info, '/gather/stories_carousel');
    await expectNoAxeViolations(page, 'carousel 1440');
    // Three in view at 1440 pixels.
    expect((await carousel(page)).count).toBe(`Slides 1 to 3 of ${STORIES}`);
    // Tab reaches previous, next, then the track.
    const previous = page.locator('.spread-carousel__previous');
    const next = page.locator('.spread-carousel__next');
    await previous.focus();
    await page.keyboard.press('Enter');
    await restsOn(page, STORIES);
    expect((await carousel(page)).count).toBe(`Slides ${STORIES} to 2 of ${STORIES}`);
    await page.keyboard.press('Tab');
    await expect(next).toBeFocused();
    await page.keyboard.press('Enter');
    await restsOn(page, 1);
    await page.keyboard.press('Tab');
    await expect(page.locator('.spread-carousel__track')).toBeFocused();
    await page.keyboard.press('ArrowLeft');
    await restsOn(page, STORIES);
    await page.keyboard.press('ArrowRight');
    await restsOn(page, 1);
    await page.keyboard.press('ArrowRight');
    await restsOn(page, 2);
    const state = await carousel(page);
    expect(state.count).toBe(`Slides 2 to 4 of ${STORIES}`);
    expect(state.live).toBe(`Slides 2 to 4 of ${STORIES}`);
    // Arrows from a link inside a slide leave the slide where it is.
    await page.locator('.spread-carousel__slide:not([data-clone])').nth(1).locator('a').first().focus();
    await page.keyboard.press('ArrowRight');
    await page.waitForTimeout(400);
    expect((await carousel(page)).count).toBe(`Slides 2 to 4 of ${STORIES}`);
    // The carousel's roles.
    await expect(page.locator('[data-spread="carousel"]')).toHaveAttribute('aria-roledescription', 'carousel');
    await expect(page.locator('[data-spread="carousel"] [data-clone]').first()).toHaveAttribute('aria-hidden', 'true');
    // A clone's controls are out of the tab order.
    expect(await page.locator('[data-spread="carousel"] [data-clone] a').evaluateAll((els) => els.every((e) => e.tabIndex === -1))).toBe(true);
    // At the last slide the first slides follow it as clones, in view: a
    // click on one acts on its real slide.
    await page.locator('.spread-carousel__previous').click();
    await restsOn(page, 1);
    await page.locator('.spread-carousel__previous').click();
    await restsOn(page, STORIES);
    const href = await page.locator('[id$="-slide-1"] a').first().getAttribute('href');
    expect(errors).toEqual([]);
    await page.locator(`[id$="-slide-${STORIES}"] + [data-clone] a`).first().click();
    await page.waitForURL((url) => url.pathname === new URL(href, url).pathname);
    await context.close();
  });

  test('at 390 pixels with touch, a swipe wraps from the last slide to the first and back', async ({ browser }, info) => {
    const { context, page, errors } = await open(browser, info, '/gather/stories_carousel', {
      viewport: { width: 390, height: 844 },
      hasTouch: true,
      isMobile: true,
    });
    await expectNoAxeViolations(page, 'carousel 390');
    let state = await carousel(page);
    expect(state.count).toBe(`1 of ${STORIES}`);
    expect(state.atStart).toBe(1);
    // The previous button wraps to the last slide.
    await page.locator('.spread-carousel__previous').tap();
    await restsOn(page, STORIES);
    state = await carousel(page);
    expect(state.count).toBe(`${STORIES} of ${STORIES}`);
    expect(state.live).toBe(`Slide ${STORIES} of ${STORIES}`);
    // Swipe on: from the last slide to the first.
    const touch = await touchPans(page);
    info.annotations.push({ type: 'swipe', description: touch ? 'touch gesture' : 'scroll gesture (synthetic touch pans nothing here)' });
    await swipe(page, -1, touch);
    await restsOn(page, 1);
    state = await carousel(page);
    expect(state.count).toBe(`1 of ${STORIES}`);
    expect(state.live).toBe(`Slide 1 of ${STORIES}`);
    // Swipe back: from the first slide to the last.
    await swipe(page, 1, touch);
    await restsOn(page, STORIES);
    state = await carousel(page);
    expect(state.count).toBe(`${STORIES} of ${STORIES}`);
    expect(state.live).toBe(`Slide ${STORIES} of ${STORIES}`);
    // The next button wraps too.
    await page.locator('.spread-carousel__next').tap();
    await restsOn(page, 1);
    expect(errors).toEqual([]);
    await context.close();
  });

  test('with script blocked it is a row that scrolls, with no controls', async ({ browser }, info) => {
    const { context, page } = await open(browser, info, '/gather/stories_carousel', {
      viewport: { width: 390, height: 844 },
      blockScripts: true,
    });
    await expect(page.locator('.spread-carousel__controls')).toHaveCount(0);
    await expect(page.locator('.spread-carousel__slide')).toHaveCount(STORIES);
    const track = page.locator('.spread-carousel__track');
    await expect(track).toHaveAttribute('tabindex', '0');
    const before = await track.evaluate((t) => ({ left: t.scrollLeft, wide: t.scrollWidth > t.clientWidth }));
    expect(before.wide, 'the row is wider than the screen').toBe(true);
    await track.focus();
    await page.keyboard.press('ArrowRight');
    await expect.poll(() => track.evaluate((t) => t.scrollLeft)).toBeGreaterThan(before.left);
    await expectNoAxeViolations(page, 'carousel without script');
    await context.close();
  });

  test('with reduced motion every move is instant and autoplay does not start', async ({ browser }, info) => {
    const { context, page } = await open(browser, info, '/gather/stories_carousel', {
      viewport: { width: 390, height: 844 },
      reducedMotion: 'reduce',
    });
    await page.locator('.spread-carousel__next').click();
    // No smooth scroll: the slide is in place at once, not on its way.
    const at = await carousel(page);
    expect(at.aligned && at.atStart).toBe(2);
    await page.locator('.spread-carousel__previous').click();
    await page.locator('.spread-carousel__previous').click();
    await restsOn(page, STORIES);
    await context.close();

    const moving = await open(browser, info, '/gather/stories_carousel_autoplay', {
      viewport: { width: 390, height: 844 },
      reducedMotion: 'reduce',
    });
    const rotation = moving.page.locator('.spread-carousel__rotation');
    await expect(rotation).toHaveAttribute('aria-label', 'Start slide rotation');
    await moving.page.waitForTimeout(3600);
    expect((await carousel(moving.page)).atStart).toBe(1);
    await moving.context.close();
  });

  test('autoplay moves on, and stops on hover, on focus and by its button', async ({ browser }, info) => {
    const { context, page, errors } = await open(browser, info, '/gather/stories_carousel_autoplay', {
      viewport: { width: 1024, height: 900 },
    });
    await expectNoAxeViolations(page, 'carousel with autoplay');
    const root = page.locator('[data-spread="carousel"]');
    const rotation = page.locator('.spread-carousel__rotation');
    // The rotation button is the first control.
    await expect(root.locator('button').first()).toHaveClass(/spread-carousel__rotation/);
    await expect(rotation).toHaveAttribute('aria-label', 'Stop slide rotation');
    expect((await carousel(page)).politeness).toBe('off');
    // It moves by itself (every 3 seconds): from the real slide it rests on
    // now to the next. It started on load, and the page settles only once
    // each slide's image is made, so which slide that is depends on how long
    // the derivatives took.
    const resting = await restingSlide(page);
    await restsOn(page, resting % STORIES + 1);

    // Hover holds it; the live region speaks meanwhile.
    await page.locator('.spread-carousel__track').hover();
    const held = (await carousel(page)).atStart;
    expect((await carousel(page)).politeness).toBe('polite');
    await page.waitForTimeout(3600);
    expect((await carousel(page)).atStart).toBe(held);
    // Away again, it moves on.
    await page.mouse.move(5, 5);
    await restsOn(page, held % STORIES + 1);

    // The button stops it.
    await rotation.click();
    await page.mouse.move(5, 5);
    await expect(rotation).toHaveAttribute('aria-label', 'Start slide rotation');
    const stopped = (await carousel(page)).atStart;
    await page.waitForTimeout(3600);
    expect((await carousel(page)).atStart).toBe(stopped);
    // And starts it again.
    await rotation.click();
    await page.mouse.move(5, 5);
    await page.locator('body').focus();
    await expect(rotation).toHaveAttribute('aria-label', 'Stop slide rotation');
    await restsOn(page, stopped % STORIES + 1);

    // Focus coming in stops it for good, until the button is pressed.
    await page.locator('.spread-carousel__next').focus();
    await expect(rotation).toHaveAttribute('aria-label', 'Start slide rotation');
    const focused = (await carousel(page)).atStart;
    await page.locator('body').focus();
    await page.waitForTimeout(3600);
    expect((await carousel(page)).atStart).toBe(focused);

    // Focus arriving on the rotation button stops it too, and leaving the
    // button without pressing it does not start it again.
    await rotation.click();
    await page.mouse.move(5, 5);
    await page.evaluate(() => document.activeElement.blur());
    await expect(rotation).toHaveAttribute('aria-label', 'Stop slide rotation');
    await rotation.focus();
    await expect(rotation).toHaveAttribute('aria-label', 'Start slide rotation');
    await page.evaluate(() => document.activeElement.blur());
    const left = (await carousel(page)).atStart;
    await page.waitForTimeout(3600);
    expect((await carousel(page)).atStart).toBe(left);
    expect(errors).toEqual([]);
    await context.close();
  });

  test('dots are a tab list naming the real slide', async ({ browser }, info) => {
    const { context, page } = await open(browser, info, '/gather/stories_carousel_autoplay', {
      viewport: { width: 390, height: 844 },
      reducedMotion: 'reduce',
    });
    const dots = page.locator('.spread-carousel__dots [role="tab"]');
    await expect(dots).toHaveCount(STORIES);
    await expect(dots.first()).toHaveAttribute('aria-selected', 'true');
    await dots.first().focus();
    await page.keyboard.press('ArrowLeft');
    await expect(dots.last()).toBeFocused();
    await expect(dots.last()).toHaveAttribute('aria-selected', 'true');
    await restsOn(page, STORIES);
    await page.keyboard.press('Home');
    await restsOn(page, 1);
    await context.close();
  });
});

test.describe('gallery', () => {
  test('keyboard alone: the lightbox traps focus, moves with the keys, loops, and gives focus back', async ({ browser }, info) => {
    const { context, page, errors } = await open(browser, info, '/gather/stories_gallery');
    await expectNoAxeViolations(page, 'gallery grid');
    const links = page.locator('a[data-lightbox-item]');
    await expect(links).toHaveCount(STORIES);
    // Without script each link is the full image.
    expect(await links.first().getAttribute('href')).toMatch(/\/files\/b478f\/01-harbour-at-dawn\.jpg$/);
    await links.first().focus();
    await page.keyboard.press('Enter');
    const dialog = page.locator('dialog.lightbox');
    await expect(dialog).toBeVisible();
    await expect(page.locator('.lightbox__close')).toBeFocused();
    await expect(page.locator('.lightbox__counter')).toHaveText(`1 of ${STORIES}`);
    // Named by its caption (the place).
    await expect(dialog).toHaveAttribute('aria-labelledby', 'lightbox-caption');
    await expect(page.locator('.lightbox__caption')).toHaveText('Viareggio');
    await expectNoAxeViolations(page, 'gallery lightbox');
    // Tab wraps inside the dialog, both ways.
    await page.keyboard.press('Tab');
    await expect(page.locator('.lightbox__previous')).toBeFocused();
    await page.keyboard.press('Shift+Tab');
    await expect(page.locator('.lightbox__close')).toBeFocused();
    for (let i = 0; i < 5; i++) {
      await page.keyboard.press('Tab');
      expect(await page.evaluate(() => !!document.activeElement.closest('dialog.lightbox'))).toBe(true);
    }
    // Left from the first image loops to the last; Right back to the first.
    await page.keyboard.press('ArrowLeft');
    await expect(page.locator('.lightbox__counter')).toHaveText(`${STORIES} of ${STORIES}`);
    await page.keyboard.press('ArrowRight');
    await expect(page.locator('.lightbox__counter')).toHaveText(`1 of ${STORIES}`);
    await page.locator('.lightbox__next').click();
    await expect(page.locator('.lightbox__counter')).toHaveText(`2 of ${STORIES}`);
    await page.keyboard.press('Escape');
    await expect(dialog).toBeHidden();
    await expect(links.first()).toBeFocused();
    expect(errors).toEqual([]);
    await context.close();
  });

  test('a swipe in the lightbox moves to the next image', async ({ browser }, info) => {
    const { context, page } = await open(browser, info, '/gather/stories_gallery', {
      viewport: { width: 390, height: 844 },
      hasTouch: true,
      isMobile: true,
    });
    await page.locator('a[data-lightbox-item]').nth(2).tap();
    await expect(page.locator('.lightbox__counter')).toHaveText(`3 of ${STORIES}`);
    const box = await page.locator('.lightbox__image').boundingBox();
    const client = await context.newCDPSession(page);
    const y = Math.round(box.y + box.height / 2);
    const touch = (type, x) => client.send('Input.dispatchTouchEvent', {
      type,
      touchPoints: type === 'touchEnd' ? [] : [{ x: Math.round(x), y }],
    });
    await touch('touchStart', box.x + box.width * 0.8);
    await touch('touchMove', box.x + box.width * 0.5);
    await touch('touchMove', box.x + box.width * 0.2);
    await touch('touchEnd', 0);
    await expect(page.locator('.lightbox__counter')).toHaveText(`4 of ${STORIES}`);
    await context.close();
  });
});

test.describe('accordion', () => {
  test('keyboard alone: one panel open at a time', async ({ browser }, info) => {
    const { context, page, errors } = await open(browser, info, '/gather/stories_accordion');
    const buttons = page.locator('.spread-accordion__toggle');
    await expect(buttons).toHaveCount(STORIES);
    // A button inside a real heading.
    expect(await buttons.first().evaluate((b) => /^H[2-6]$/.test(b.parentElement.tagName))).toBe(true);
    await expect(buttons.first()).toHaveAttribute('aria-expanded', 'true');
    await expect(buttons.nth(1)).toHaveAttribute('aria-expanded', 'false');
    await expectNoAxeViolations(page, 'accordion');
    await buttons.first().focus();
    // Tab goes from the open panel's button through its panel to the next.
    await buttons.nth(1).focus();
    await page.keyboard.press('Enter');
    await expect(buttons.nth(1)).toHaveAttribute('aria-expanded', 'true');
    await expect(buttons.first()).toHaveAttribute('aria-expanded', 'false');
    const panel = await buttons.nth(1).getAttribute('aria-controls');
    await expect(page.locator(`#${panel}`)).toBeVisible();
    await page.keyboard.press('Space');
    await expect(buttons.nth(1)).toHaveAttribute('aria-expanded', 'false');
    await expect(page.locator(`#${panel}`)).toBeHidden();
    expect(errors).toEqual([]);
    await context.close();
  });

  test('rows loaded in place join the accordion, one open at a time', async ({ browser }, info) => {
    const { context, page, errors } = await open(browser, info, '/gather/stories_accordion_more');
    const accordion = page.locator('[data-spread="accordion"]');
    const buttons = accordion.locator('.spread-accordion__toggle');
    await expect(buttons).toHaveCount(5);
    await page.locator('.spread-load-more__link').click();
    await expect(buttons).toHaveCount(10);
    await expect(accordion).toHaveCount(1);
    const added = buttons.nth(7);
    await expect(added).toHaveAttribute('aria-expanded', 'false');
    await expect(page.locator(`#${await added.getAttribute('aria-controls')}`)).toBeHidden();
    await expect(buttons.first()).toHaveAttribute('aria-expanded', 'true');
    await added.click();
    await expect(added).toHaveAttribute('aria-expanded', 'true');
    await expect(page.locator(`#${await added.getAttribute('aria-controls')}`)).toBeVisible();
    await expect(buttons.first()).toHaveAttribute('aria-expanded', 'false');
    // Ten panels: none is a region now.
    await expect(accordion.locator('[role="region"]')).toHaveCount(0);
    await expectNoAxeViolations(page, 'accordion loaded in place');
    expect(errors).toEqual([]);
    await context.close();
  });

  test('without script every panel shows under its heading', async ({ browser }, info) => {
    const { context, page } = await open(browser, info, '/gather/stories_accordion', { blockScripts: true });
    await expect(page.locator('.spread-accordion__heading')).toHaveCount(STORIES);
    await expect(page.locator('.spread-accordion__panel').last()).toBeVisible();
    await context.close();
  });
});

test.describe('tabs', () => {
  test('keyboard alone: roving focus, manual activation, Home and End', async ({ browser }, info) => {
    const { context, page, errors } = await open(browser, info, '/gather/stories_tabs');
    const tabs = page.locator('[role="tab"].spread-tabs__tab');
    await expect(tabs).toHaveCount(6);
    await expect(tabs.first()).toHaveAttribute('aria-selected', 'true');
    await expect(tabs.first()).toHaveText('Viareggio');
    expect(await tabs.evaluateAll((all) => all.map((t) => t.tabIndex))).toEqual([0, -1, -1, -1, -1, -1]);
    await expectNoAxeViolations(page, 'tabs 1440');
    await tabs.first().focus();
    await page.keyboard.press('ArrowRight');
    await expect(tabs.nth(1)).toBeFocused();
    // Manual activation: focus moved, the selection did not.
    await expect(tabs.first()).toHaveAttribute('aria-selected', 'true');
    await page.keyboard.press('Enter');
    await expect(tabs.nth(1)).toHaveAttribute('aria-selected', 'true');
    const panel = await tabs.nth(1).getAttribute('aria-controls');
    await expect(page.locator(`#${panel}`)).toBeVisible();
    await page.keyboard.press('End');
    await expect(tabs.last()).toBeFocused();
    await page.keyboard.press('ArrowRight');
    await expect(tabs.first()).toBeFocused();
    await page.keyboard.press('Home');
    await expect(tabs.first()).toBeFocused();
    // Tab moves from the tab list into the panel.
    await page.keyboard.press('Tab');
    expect(await page.evaluate(() => document.activeElement.getAttribute('role'))).toBe('tabpanel');
    // And Shift+Tab comes back on the selected tab, not the one focus had
    // last moved to.
    await page.keyboard.press('Shift+Tab');
    await expect(tabs.nth(1)).toBeFocused();
    await expect(tabs.nth(1)).toHaveAttribute('aria-selected', 'true');
    expect(errors).toEqual([]);
    await context.close();
  });

  test('below the breakpoint the tabs are an accordion', async ({ browser }, info) => {
    const { context, page } = await open(browser, info, '/gather/stories_tabs', { viewport: { width: 390, height: 844 } });
    await expect(page.locator('[role="tab"]')).toHaveCount(0);
    const buttons = page.locator('.spread--tabs .spread-accordion__toggle');
    await expect(buttons).toHaveCount(6);
    await expect(buttons.first()).toHaveAttribute('aria-expanded', 'true');
    await buttons.nth(2).focus();
    await page.keyboard.press('Enter');
    await expect(buttons.nth(2)).toHaveAttribute('aria-expanded', 'true');
    await expectNoAxeViolations(page, 'tabs 390');
    // Wider again, the tab list comes back with the focused section's tab
    // selected and focused, and narrower again its button keeps both.
    await page.setViewportSize({ width: 1024, height: 844 });
    const tabs = page.locator('[role="tab"]');
    await expect(tabs).toHaveCount(6);
    await expect(tabs.nth(2)).toHaveAttribute('aria-selected', 'true');
    await expect(tabs.nth(2)).toBeFocused();
    await page.setViewportSize({ width: 390, height: 844 });
    await expect(buttons).toHaveCount(6);
    await expect(buttons.nth(2)).toHaveAttribute('aria-expanded', 'true');
    await expect(buttons.nth(2)).toBeFocused();
    await context.close();
  });

  test('below the breakpoint, beside an accordion, no two panels share an id', async ({ browser }, info) => {
    const context = await browser.newContext({
      baseURL: info.project.use.baseURL,
      storageState: '.auth/admin.json',
      viewport: { width: 390, height: 844 },
    });
    const page = await context.newPage();
    // The page as it is with an accordion spread above its tabs: the
    // accordion linked with a version, as a page links it, while `tabs.js`
    // imports it with none.
    const item = (n) =>
      `<section class="spread-accordion__item"><h3 class="spread-accordion__heading">Beside ${n}</h3>` +
      `<div class="spread-accordion__panel"><p>Text ${n}</p></div></section>`;
    await page.route('**/gather/stories_tabs', async (route) => {
      const response = await route.fetch();
      const html = await response.text();
      const [script] = html.match(/<script type="module" src="[^"]*tabs\.js\?v=[^"]*"><\/script>/);
      const both = html
        .replace(script, `${script.replace('tabs.js', 'accordion.js')}${script}`)
        .replace(
          /<main[^>]*>/,
          (main) => `${main}<div data-behaviour="accordion" data-spread="accordion" data-open="one" data-first-open="true">${item(1)}${item(2)}</div>`,
        );
      await route.fulfill({ response, body: both });
    });
    const modules = [];
    page.on('request', (request) => {
      if (request.url().includes('/behaviours/accordion.js')) modules.push(request.url());
    });
    await page.goto('/gather/stories_tabs', { waitUntil: 'networkidle' });
    expect(modules, 'the page holds the accordion twice').toHaveLength(2);
    const buttons = page.locator('.spread-accordion__toggle');
    await expect(buttons).toHaveCount(8);
    const ids = await page.evaluate(() => [...document.querySelectorAll('[id]')].map((e) => e.id));
    expect(ids.filter((id, i) => ids.indexOf(id) !== i)).toEqual([]);
    // Each button opens its own panel, and only its own accordion's closes.
    const tab = page.locator('.spread--tabs .spread-accordion__toggle');
    await expect(tab.first()).toHaveAttribute('aria-expanded', 'true');
    await buttons.nth(1).click();
    await expect(page.getByText('Text 2')).toBeVisible();
    await expect(page.getByText('Text 1')).toBeHidden();
    await expect(page.locator('.spread--tabs .spread-tabs__panel').first()).toBeVisible();
    await tab.nth(1).click();
    await expect(page.locator('.spread--tabs .spread-tabs__panel').nth(1)).toBeVisible();
    await expect(page.getByText('Text 2')).toBeVisible();
    await context.close();
  });
});

test.describe('page sizes, empty texts and card links (B478l)', () => {
  const SIZED = '/gather/stories_sized';
  const cards = (page) => page.locator('main .spread--grid .lens--card');
  /** The page's links outside the pager and the form, by address. */
  const cardLinks = (page) => cards(page).evaluateAll((all) =>
    all.map((card) => [...card.querySelectorAll('a[href]')].map((a) => a.textContent.trim())));

  for (const width of [390, 1440]) {
    test(`a reader without script chooses the page's size, at ${width}`, async ({ browser }, info) => {
      const { context, page } = await open(browser, info, SIZED, {
        blockScripts: true, viewport: { width, height: 900 },
      });
      await expect(cards(page)).toHaveCount(6);
      const size = page.getByLabel('Results per page');
      await expect(size).toHaveValue('6');
      expect(await size.locator('option').allTextContents()).toEqual(['6', '12', 'All']);
      await expectNoAxeViolations(page, `the default size at ${width}`);

      await size.selectOption('12');
      await page.locator('.gather-query button[type="submit"], .gather-query input[type="submit"]').first().click();
      await page.waitForURL(/per_page=12/);
      await expect(cards(page)).toHaveCount(12);
      await page.locator('.pager a[rel="next"], .pager a').last().click();
      await page.waitForURL(/per_page=12/);
      await expect(cards(page)).toHaveCount(STORIES - 12);
      await expect(page.getByLabel('Results per page')).toHaveValue('12');

      await page.goto(`${SIZED}?per_page=all`);
      await expect(cards(page)).toHaveCount(STORIES);
      await expect(page.getByLabel('Results per page')).toHaveValue('all');
      await expect(page.locator('main .pager')).toHaveCount(0);
      await expectNoAxeViolations(page, `every story at ${width}`);
      await context.close();
    });

    test(`a filter that finds none says so, at ${width}`, async ({ browser }, info) => {
      const { context, page } = await open(browser, info, `${SIZED}?title=zeppelin`, {
        viewport: { width, height: 900 },
      });
      await expect(page.getByText('No story has that in its title.')).toBeVisible();
      await expect(page.getByText('No stories have been told yet.')).toHaveCount(0);
      await expectNoAxeViolations(page, `no matches at ${width}`);
      await page.goto('/gather/stories_none', { waitUntil: 'networkidle' });
      await expect(page.locator('main').getByText('Nothing to list yet.')).toBeVisible();
      await expectNoAxeViolations(page, `no content at ${width}`);
      await context.close();
    });
  }

  test('a card is one link, which covers it and leaves its other links reachable', async ({ browser }, info) => {
    const { context, page } = await open(browser, info, SIZED);
    const links = await cardLinks(page);
    expect(links.map((names) => names.length)).toEqual([1, 1, 1, 1, 1, 1]);
    const names = links.flat();
    expect(new Set(names).size).toBe(names.length);

    // Another link in the card, as a byline or a category draws one.
    const card = cards(page).first();
    await card.evaluate((el) => {
      const p = document.createElement('p');
      p.innerHTML = '<a href="/other" class="other-link">Another page</a>';
      el.append(p);
    });
    await card.scrollIntoViewIfNeeded();
    // What a pointer meets at the middle of the photo, at the card's own
    // corner and on the other link.
    const met = await card.evaluate((el) => {
      const at = (x, y) => document.elementFromPoint(x, y)?.closest('a')?.className ?? null;
      const middle = (box) => [box.left + box.width / 2, box.top + box.height / 2];
      const box = el.getBoundingClientRect();
      return {
        photo: at(...middle(el.querySelector('img').getBoundingClientRect())),
        corner: at(box.left + 12, box.top + 12),
        other: at(...middle(el.querySelector('.other-link').getBoundingClientRect())),
      };
    });
    expect(met).toEqual({ photo: 'lens__card-link', corner: 'lens__card-link', other: 'other-link' });

    // A lens nested in the card keeps its own links, and a control its own
    // place (a map popup's button).
    const nested = await card.evaluate((el) => {
      const inner = document.createElement('div');
      inner.innerHTML = '<article class="lens lens--card"><h3 class="lens__title"><a href="/inner" class="inner-link">Another item</a></h3></article>' +
        '<div class="map__canvas" style="block-size:60px"></div>';
      el.append(inner);
      const at = (inside) => {
        inside.scrollIntoView({ block: 'center', behavior: 'instant' });
        const box = inside.getBoundingClientRect();
        return document.elementFromPoint(box.left + box.width / 2, box.top + box.height / 2);
      };
      const link = at(inner.querySelector('.inner-link'))?.className;
      const map = at(inner.querySelector('.map__canvas'))?.className;
      // Through the stylesheet: the page's policy refuses an inline one.
      document.styleSheets[0].insertRule('.placed-control { position: absolute; }', 0);
      const control = document.createElement('a');
      control.href = '#close';
      control.className = 'placed-control';
      inner.append(control);
      const position = getComputedStyle(control).position;
      inner.remove();
      el.scrollIntoView({ block: 'nearest', behavior: 'instant' });
      return { link, map, position };
    });
    expect(nested).toEqual({ link: 'inner-link', map: 'map__canvas', position: 'absolute' });

    // One stop for the card by keyboard, its ring drawn round the card.
    const link = card.locator('.lens__card-link');
    await link.focus();
    await page.keyboard.press('Tab');
    await expect(card.locator('.other-link')).toBeFocused();
    await page.keyboard.press('Shift+Tab');
    await expect(link).toBeFocused();
    const ring = await link.evaluate((el) => {
      const style = getComputedStyle(el, '::after');
      const card = el.closest('.lens').getBoundingClientRect();
      return {
        style: style.outlineStyle,
        width: parseFloat(style.outlineWidth),
        covers: Math.abs(parseFloat(style.width) - card.width) < 4 && Math.abs(parseFloat(style.height) - card.height) < 4,
      };
    });
    expect(ring).toEqual({ style: 'solid', width: 3, covers: true });
    await expectNoAxeViolations(page, 'a card in focus');
    await context.close();
  });

  test('the builder shows the page sizes, texts and card link and saves them as they are', async ({ browser }, info) => {
    const { context, page } = await open(browser, info, '/admin/gather/stories_sized/edit');
    // What Save submits, kept from the server: nothing here is written.
    const saved = async () => {
      let posted;
      await page.route('**/admin/gather/stories_sized/save', async (route) => {
        if (route.request().method() !== 'POST') return route.continue();
        posted = new URLSearchParams(route.request().postData());
        return route.fulfill({ status: 204 });
      });
      await page.locator('#gather-form button[type="submit"]').first().click();
      await expect.poll(() => posted?.get('display_json') ?? null).not.toBeNull();
      await page.unroute('**/admin/gather/stories_sized/save');
      return JSON.parse(posted.get('display_json'));
    };
    await expect(page.locator('#page_sizes')).toHaveValue('12');
    await expect(page.locator('#page_sizes_all')).toBeChecked();
    await expect(page.locator('#row_card_link')).toBeChecked();
    await expect(page.locator('#no_matches_text')).toHaveValue(/No story has that in its title/);
    const kept = await saved();
    expect(kept.page_sizes).toEqual({ sizes: [12], all: true });
    expect(kept.row).toMatchObject({ lens: 'card', card_link: true });
    expect(kept.no_matches_text).toContain('No story has that in its title');

    await page.locator('#page_sizes').fill('24, 12');
    await page.locator('#page_sizes_all').uncheck();
    await page.locator('#row_card_link').uncheck();
    await page.locator('#no_matches_text').fill('');
    const changed = await saved();
    expect(changed.page_sizes.sizes.toSorted((a, b) => a - b)).toEqual([12, 24]);
    expect(changed.page_sizes.all ?? false).toBe(false);
    expect(changed.row.card_link ?? false).toBe(false);
    expect(changed.no_matches_text ?? null).toBeNull();
    await context.close();
  });

  test('a sidebar that holds a tile narrows the images beside it, an empty one does not', async ({ browser }, info) => {
    const { context, page } = await open(browser, info, SIZED);
    const sizes = () => page.locator('main .lens img[sizes]').first().getAttribute('sizes');
    // The stock theme: a page of 1200 pixels less a sidebar of 340, in three.
    expect(await sizes()).toMatch(/^\(min-width: 1200px\) 287px, .*, 100vw$/);
    await page.goto('/gather/stories_carousel', { waitUntil: 'networkidle' });
    await expect(page.locator('.region--sidebar .tile')).toHaveCount(0);
    expect(await sizes()).not.toMatch(/ - \d+px/);
    await context.close();
  });

  test('tile titles keep the page\'s headings in order, and an empty tile can leave its own out', async ({ browser }, info) => {
    const { context, page } = await open(browser, info, SIZED);
    await expect(page.locator('#tile-stories_first > h2.tile__title')).toHaveText('First stories');
    await expect(page.locator('#tile-stories_third > h3.tile__title')).toHaveText('More stories');
    await expect(page.locator('#tile-stories_first h3')).toHaveCount(3);
    await expect(page.locator('#tile-stories_third h4')).toHaveCount(2);
    await expect(page.locator('#tile-stories_silent')).toBeVisible();
    await expect(page.locator('#tile-stories_silent .tile__title')).toHaveCount(0);
    const { violations } = await new AxeBuilder({ page }).withRules(['heading-order']).analyze();
    expect(violations.flatMap((v) => v.nodes.map((n) => n.html))).toEqual([]);
    await context.close();
  });
});
