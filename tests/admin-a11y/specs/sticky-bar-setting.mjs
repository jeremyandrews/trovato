// The stock theme's sticky bar turned on and off as an administrator does
// (b547.spec.mjs, b628.spec.mjs).
import { expect } from '@playwright/test';

/** The sticky bar on or off, through the customise screen. */
export async function setStickyBar(browser, info, on) {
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
