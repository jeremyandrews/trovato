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
  const baseURL = siteBase();
  const context = await page.context().browser().newContext({ baseURL, storageState: { cookies: [], origins: [] } });
  const visitor = await context.newPage();
  // The item comes from what the visitor is shown, so it is one they may read.
  await visitor.goto('/');
  const first = visitor.locator('main a[href*="/item/"]').first();
  const href = await first.getAttribute('href');
  const title = (await first.innerText()).trim();
  const id = href.split('/item/')[1].split(/[/?#]/)[0];
  const setAlias = async (value) => {
    // A save that does not leave the edit form within 20 s is tried again (three attempts)
    // from a fresh load, so one slow response does not spend the whole test budget.
    for (let attempt = 1; ; attempt++) {
      await page.goto(`/admin/content/${id}/edit`);
      // Let the form's scripts finish before the submit is pressed.
      await page.waitForLoadState('networkidle').catch(() => {});
      await page.fill('#url_alias', value);
      try {
        await Promise.all([
          page.waitForURL((u) => !u.pathname.endsWith('/edit'), { timeout: 20000 }),
          page.click('form [type=submit]#op'),
        ]);
        return;
      } catch (err) {
        if (attempt >= 3) {
          const notes = await page.locator('[role=alert], .messages, .form-error').allInnerTexts().catch(() => []);
          err.message += `\nform messages: ${JSON.stringify(notes)}`;
          throw err;
        }
      }
    }
  };
  await setAlias(alias);
  try {
    await body({ id, title, alias, visitor });
  } finally {
    await context.close();
    await setAlias('');
  }
}

function siteBase() {
  return process.env.ADMIN_A11Y_BASE || 'http://localhost:3199';
}
