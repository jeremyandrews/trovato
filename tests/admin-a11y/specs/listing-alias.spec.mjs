// BL-22: a stock listing links an item by its alias, not /item/{uuid}.
// Checks the links as the browser renders them. The seeded items have no
// alias, so the spec gives one item an alias and removes it afterwards.
import { test, expect } from '@playwright/test';
import { withAliasedItem } from './helpers.mjs';

const SHOTS = process.env.B377_SHOTS;
const ALIAS = '/b377-listing-alias-check';

for (const listing of ['/', '/blog']) {
  test(`the listing at ${listing} links an aliased item by its alias`, async ({ page }, info) => {
    await withAliasedItem(page, ALIAS, async ({ id, title, alias, visitor }) => {
      await visitor.goto(listing);
      const link = visitor.locator('main a', { hasText: title }).first();
      await expect(link).toBeVisible();
      await expect(link).toHaveAttribute('href', alias);
      // No link in the rendered listing names this item by its id.
      await expect(visitor.locator(`main a[href*="${id}"]`)).toHaveCount(0);
      await link.hover();
      if (SHOTS && info.project.name === 'light') {
        await visitor.screenshot({ path: `${SHOTS}/listing${listing === '/' ? '-front' : '-blog'}.png`, fullPage: true });
      }
    });
  });
}
