// The box a page or a tag is picked in (static/js/record-ref.js) in a browser, on
// a menu link's form and on an ordinary item form: a combobox worked with the keys
// alone, whose list is said to a screen reader, and which without script is a box
// with a button. The link it saves is removed again.
//
// And the way from a menu link to its words, whose pages the sweep of axe.spec does not open
// for a link.
import { test, expect } from '@playwright/test';
import AxeBuilder from '@axe-core/playwright';
import { useProjectLanguage } from './helpers.mjs';

useProjectLanguage(test);

const TAGS = ['wcag2a', 'wcag2aa', 'wcag21a', 'wcag21aa', 'wcag22a', 'wcag22aa'];
const MENU = '/admin/structure/menus/partner_links';

/** The start of a title of a published page of the site. */
async function beginning(page) {
  const context = await page.context().browser().newContext({
    baseURL: test.info().project.use.baseURL,
    storageState: { cookies: [], origins: [] },
  });
  const visitor = await context.newPage();
  await visitor.goto('/');
  const title = (await visitor.locator('main a[href*="/item/"]').first().innerText()).trim();
  await context.close();
  return title.slice(0, 5);
}

/** The keys on `box`, whose list is `list`: opened, gone through, closed, chosen. */
async function worksByKeys(page, box, list, typed) {
  await box.focus();
  await expect(box).toHaveAttribute('role', 'combobox');
  await expect(box).toHaveAttribute('aria-expanded', 'false');
  await page.keyboard.type(typed);
  const options = list.locator('[role=option]');
  await expect(options.first()).toBeVisible();
  await expect(list).toHaveAttribute('role', 'listbox');
  await expect(box).toHaveAttribute('aria-expanded', 'true');
  await expect(box).toHaveAttribute('aria-controls', await list.getAttribute('id'));
  await expect(page.locator('#trovato-announcements')).not.toBeEmpty();

  await page.keyboard.press('ArrowDown');
  const first = await options.first().getAttribute('id');
  await expect(box).toHaveAttribute('aria-activedescendant', first);
  await expect(options.first()).toHaveAttribute('aria-selected', 'true');
  await expect(box).toBeFocused();

  const axe = await new AxeBuilder({ page }).withTags(TAGS).analyze();
  expect(axe.violations.map((v) => `${v.id}: ${v.nodes.map((n) => n.target).join(' ')}`)).toEqual([]);

  await page.keyboard.press('Escape');
  await expect(box).toHaveAttribute('aria-expanded', 'false');
  await expect(list).toBeHidden();
  await page.keyboard.press('ArrowDown');
  await expect(options.first()).toBeVisible();
  await page.keyboard.press('ArrowUp');
  await page.keyboard.press('ArrowDown');
  await expect(box).toHaveAttribute('aria-activedescendant', first);
  const title = await options.first().getAttribute('data-title');
  const address = page.url();
  await page.keyboard.press('Enter');
  await expect(list).toBeHidden();
  await expect(box).toHaveValue(title);
  expect(page.url(), 'Enter in the list does not send the form').toBe(address);
  return title;
}

test('a page is picked for a menu link with the keys alone', async ({ page }) => {
  const typed = await beginning(page);
  await page.goto(`${MENU}/add`);
  const box = page.locator('#page_autocomplete');
  await expect(page.locator('#path')).toBeHidden();
  const title = await worksByKeys(page, box, page.locator('#page_results'), typed);
  await expect(page.locator('#page')).toHaveValue(/^[0-9a-f-]{36}$/);

  const text = `Picked by keys ${test.info().project.name}`;
  await page.locator('#title').fill(text);
  await Promise.all([page.waitForURL((u) => u.pathname === MENU), page.keyboard.press('Enter')]);
  const row = page.locator('tr', { hasText: text });
  await expect(row).toContainText(title);
  const edit = await row.locator('a[href$="/edit"]').first().getAttribute('href');
  await page.goto(edit);
  await expect(page.locator('#page_autocomplete')).toHaveValue(title);
  await page.goto(edit.replace(/edit$/, 'delete'));
  await Promise.all([page.waitForURL((u) => u.pathname === MENU), page.locator('main form [type=submit]').click()]);
  await expect(page.locator('tr', { hasText: text })).toHaveCount(0);
});

test('the choice shows the box it is about', async ({ page }) => {
  await page.goto(`${MENU}/add`);
  await expect(page.locator('#page_autocomplete')).toBeVisible();
  await page.locator('input[name=leads][value=path]').check();
  await expect(page.locator('#path')).toBeVisible();
  await expect(page.locator('#page_autocomplete')).toBeHidden();
});

test('a tag is picked on an ordinary item form with the keys alone', async ({ page }) => {
  await page.goto('/item/add/blog');
  const box = page.locator('.record-ref-autocomplete').first();
  const hidden = await box.getAttribute('data-hidden-field');
  const list = page.locator(`[id="${hidden}_results"]`);
  // The generated tags are Topic 1 and on.
  await worksByKeys(page, box, list, 'Topic');
  await expect(page.locator(`[id="${hidden}"]`)).not.toHaveValue('');
});

test('without script a page is found with the button and chosen', async ({ page }) => {
  const typed = await beginning(page);
  const context = await page.context().browser().newContext({
    baseURL: test.info().project.use.baseURL,
    storageState: '.auth/admin.json',
    javaScriptEnabled: false,
    viewport: test.info().project.use.viewport,
  });
  const plain = await context.newPage();
  await plain.goto(`${MENU}/add`);
  await plain.locator('#title').fill('Never saved');
  await plain.locator('#page_autocomplete').fill(typed);
  await plain.locator('button[name=find_pages]').click();
  expect(await plain.locator('input[name=found]').count()).toBeGreaterThan(0);
  await expect(plain.locator('#title')).toHaveValue('Never saved');
  await context.close();
});

test('a menu link leads to its words from its row and from its form', async ({ page }) => {
  const clean = async () => {
    const axe = await new AxeBuilder({ page }).withTags(TAGS).analyze();
    expect(axe.violations.map((v) => `${v.id}: ${v.nodes.map((n) => n.target).join(' ')}`)).toEqual([]);
  };
  // fixtures/bg15v: Plants, and Search the plants under it.
  const link = '01a2b15f-0000-7000-8000-00000000015a';
  await page.goto(MENU);
  const action = page.locator(`#act-translate-${link}`);
  await expect(action).toHaveAccessibleName(/Plants/);
  await clean();
  await page.goto(`${MENU}/${link}/edit`);
  await clean();
  const tab = page.locator(`.local-tasks a[href$="/${link}/translate"]`);
  await expect(tab).toHaveAccessibleName(/: Plants$/);
  // Its name begins with the word that is seen (WCAG 2.5.3).
  expect(await tab.getAttribute('aria-label')).toContain((await tab.innerText()).trim());
  await Promise.all([page.waitForURL((u) => u.pathname.endsWith(`/${link}/translate`)), tab.press('Enter')]);
  await clean();
  await page.goto(`/admin/content/${link}/translate/it`);
  await expect(page.locator('#title')).toBeVisible();
  await expect(page.locator('#weight, #parent_id, #path')).toHaveCount(0);
  await clean();
  await expect(page.locator(`main a[href="${MENU}/${link}/edit"]`).first()).toBeVisible();
});
