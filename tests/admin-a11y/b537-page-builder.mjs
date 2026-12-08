// Run against a seeded site with a populated Landing page. The account must
// have edit access and use page builder. B537_ITEM is its item UUID.
import { chromium } from 'playwright';
import AxeBuilder from '@axe-core/playwright';
import { fileURLToPath } from 'node:url';

const { ADMIN_A11Y_BASE, ADMIN_A11Y_USER, ADMIN_A11Y_PASSWORD, B537_ITEM } = process.env;
if (![ADMIN_A11Y_BASE, ADMIN_A11Y_USER, ADMIN_A11Y_PASSWORD, B537_ITEM].every(Boolean)) {
  throw new Error('Set the site URL, editor credentials and B537_ITEM.');
}
const out = fileURLToPath(new URL('../../docs/images/admin-ux/b537/', import.meta.url));
const browser = await chromium.launch();
try {
  const context = await browser.newContext({ baseURL: ADMIN_A11Y_BASE });
  const page = await context.newPage();
  await page.goto('/user/login');
  await page.locator('#username').fill(ADMIN_A11Y_USER);
  await page.locator('#password').fill(ADMIN_A11Y_PASSWORD);
  await Promise.all([
    page.waitForURL(url => !url.pathname.startsWith('/user/login')),
    page.click('form [type=submit]'),
  ]);
  await page.goto(`/item/${B537_ITEM}/edit`);
  await page.locator('[data-puck-component] a[href]').first().waitFor();
  await page.evaluate(() => document.fonts.ready);

  for (const colorScheme of ['light', 'dark']) {
    await page.emulateMedia({ colorScheme });
    for (const width of [1440, 390]) {
      await page.setViewportSize({ width, height: 900 });
      await page.screenshot({ path: `${out}editor-${colorScheme}-${width}.png` });
    }
  }

  await page.emulateMedia({ colorScheme: 'light' });
  await page.setViewportSize({ width: 1440, height: 900 });
  await page.screenshot({ path: `${out}editor-full.png`, fullPage: true });
  const { violations } = await new AxeBuilder({ page })
    .withTags(['wcag2a', 'wcag2aa', 'wcag21a', 'wcag21aa', 'wcag22aa'])
    .analyze();
  console.log(JSON.stringify(violations.map(({ id, impact, nodes }) => ({
    id, impact, targets: nodes.map(node => node.target),
  })), null, 2));
  if (violations.length) process.exitCode = 1;
} finally {
  await browser.close();
}
