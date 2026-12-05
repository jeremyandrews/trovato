import { expect } from '@playwright/test';

/** Set the signed-in admin's language preference (and nothing else). */
export async function setLanguage(page, language) {
  await page.goto('/admin/preferences');
  await page.selectOption('#language', language);
  await Promise.all([page.waitForURL('**/admin/preferences'), page.click('form#admin_preferences_form [type=submit]')]);
}

/** Before each test in the rtl project: the right-to-left pseudo locale. */
export function useProjectLanguage(test) {
  test.beforeAll(async ({ browser }, info) => {
    const language = info.project.metadata?.language;
    if (!language) return;
    const page = await browser.newPage({ storageState: '.auth/admin.json', baseURL: info.project.use.baseURL });
    await setLanguage(page, language);
    await page.close();
  });
  test.afterAll(async ({ browser }, info) => {
    if (!info.project.metadata?.language) return;
    const page = await browser.newPage({ storageState: '.auth/admin.json', baseURL: info.project.use.baseURL });
    await setLanguage(page, 'en');
    await page.close();
  });
}

/** No horizontal page scroll (WCAG 1.4.10 reflow, at 320 CSS pixels). */
export async function expectNoPageScroll(page) {
  const overflow = await page.evaluate(() => document.documentElement.scrollWidth - document.documentElement.clientWidth);
  expect(overflow, 'the page scrolls sideways').toBeLessThanOrEqual(0);
}

/**
 * Give the first item the front page lists a URL alias through the admin edit
 * form, run `body({ id, title, alias, visitor })`, and take the alias off
 * again. `visitor` is a page in a fresh signed-out context, so checks of the
 * public pages see what an anonymous visitor sees. The seeded site has no
 * item aliases, so a check of alias links needs one.
 */
export async function withAliasedItem(page, alias, body) {
  await page.goto('/');
  const first = page.locator('main a[href*="/item/"]').first();
  const href = await first.getAttribute('href');
  const title = (await first.innerText()).trim();
  const id = href.split('/item/')[1].split(/[/?#]/)[0];
  const setAlias = async (value) => {
    await page.goto(`/admin/content/${id}/edit`);
    await page.fill('#url_alias', value);
    await Promise.all([page.waitForURL((u) => !u.pathname.endsWith('/edit')), page.click('form [type=submit]#op')]);
  };
  const origin = new URL(page.url()).origin;
  await setAlias(alias);
  const context = await page.context().browser().newContext({ baseURL: origin, storageState: { cookies: [], origins: [] } });
  const visitor = await context.newPage();
  try {
    await body({ id, title, alias, visitor });
  } finally {
    await context.close();
    await setAlias('');
  }
}
