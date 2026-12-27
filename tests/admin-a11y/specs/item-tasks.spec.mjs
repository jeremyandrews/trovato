// The edit bar on a public item page (B657, docs/design/themes.md, "The edit
// bar"): the signed-in administrator sees View, Edit and Revisions above the
// page. Axe on the page with the bar, light and dark; the walk from the top of
// the page to Edit by Tab alone; no sideways scroll at 320 px; and nothing of
// it for a visitor.
import { test, expect } from '@playwright/test';
import AxeBuilder from '@axe-core/playwright';
import { expectNoPageScroll, useProjectLanguage } from './helpers.mjs';

const TAGS = ['wcag2a', 'wcag2aa', 'wcag21a', 'wcag21aa', 'wcag22a', 'wcag22aa'];

useProjectLanguage(test);

/** The address of the first item the front page lists. */
async function itemPath(page) {
  await page.goto('/');
  const href = await page.locator('main a[href*="/item/"]').first().getAttribute('href');
  return new URL(href, page.url()).pathname;
}

/** The page's scheme as this project's reader asks for it: the stock theme
 * stays light unless the reader chooses dark in the footer. */
async function chooseScheme(page, info) {
  if (info.project.name !== 'dark') return;
  await page.locator('.scheme-choice input[value=dark]').check();
  await expect(page.locator('html')).toHaveAttribute('data-scheme', 'dark');
}

test('axe finds nothing on an item page with the edit bar', async ({ page }, info) => {
  await page.goto(await itemPath(page));
  await chooseScheme(page, info);
  const bar = page.locator('nav.item-tasks');
  await expect(bar).toBeVisible();
  const results = await new AxeBuilder({ page }).include('nav.item-tasks').withTags(TAGS).analyze();
  const found = results.violations.map((v) => `${v.id}: ${v.nodes.map((n) => n.target.join(' ')).join(', ')}`);
  expect(found, 'axe violations in the bar').toEqual([]);
  // The whole page, so the bar beside the page's own landmarks counts too.
  const whole = await new AxeBuilder({ page }).withTags(TAGS).analyze();
  expect(whole.violations.map((v) => `${v.id}: ${v.nodes.map((n) => n.target.join(' ')).join(', ')}`)).toEqual([]);
  // Undecided is not clean: every word of the bar has a contrast axe read.
  const undecided = results.incomplete.filter((v) => v.id === 'color-contrast');
  expect(undecided, 'contrast axe could not decide').toEqual([]);
  await expectNoPageScroll(page);
});

test('Tab from the top of the page reaches View, then Edit, and Enter opens the form', async ({ page }) => {
  const path = await itemPath(page);
  await page.goto(path);
  const links = page.locator('nav.item-tasks a');
  await page.keyboard.press('Tab');
  await expect(links.nth(0)).toBeFocused();
  await expect(links.nth(0)).toHaveAttribute('aria-current', 'page');
  await page.keyboard.press('Tab');
  const edit = links.nth(1);
  await expect(edit).toBeFocused();
  const ring = await edit.evaluate((el) => {
    const style = getComputedStyle(el);
    return { style: style.outlineStyle, width: parseFloat(style.outlineWidth), height: el.getBoundingClientRect().height };
  });
  expect(ring.style, 'a visible focus ring').not.toBe('none');
  expect(ring.width).toBeGreaterThanOrEqual(2);
  expect(ring.height, 'a target of at least 24 px').toBeGreaterThanOrEqual(24);
  await Promise.all([page.waitForURL('**/admin/content/*/edit'), page.keyboard.press('Enter')]);
  await expect(page.locator('main form').first()).toBeVisible();
});

test('the bar is left out of print, and a visitor never gets it', async ({ page, browser }, info) => {
  const path = await itemPath(page);
  await page.goto(path);
  await expect(page.locator('nav.item-tasks')).toBeVisible();
  await page.emulateMedia({ media: 'print' });
  await expect(page.locator('nav.item-tasks')).toBeHidden();

  const context = await browser.newContext({
    baseURL: info.project.use.baseURL,
    storageState: { cookies: [], origins: [] },
  });
  const visitor = await context.newPage();
  await visitor.goto(path);
  await expect(visitor.locator('.item-tasks')).toHaveCount(0);
  await context.close();
});
