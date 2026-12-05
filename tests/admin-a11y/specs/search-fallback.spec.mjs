// BL-100: a site with no Pagefind index still shows the visitor the results
// the server found. The seeded site builds no index, and the spec also
// answers the index's address with a 404, so the check holds wherever it runs.
//
// Checks what is rendered and visible, not the HTML string.
import { test, expect } from '@playwright/test';
import { withAliasedItem } from './helpers.mjs';

const SHOTS = process.env.B377_SHOTS;
const ALIAS = '/b377-search-alias-check';

test('with no search index the server results are visible and link by alias', async ({ page }, info) => {
  await page.route('**/pagefind/**', (route) => route.fulfill({ status: 404, body: 'not found' }));

  await withAliasedItem(page, ALIAS, async ({ title, alias }) => {
    // A word that belongs to this item: the seeded titles read "Post 7: linen juniper summit".
    const word = title.split(/\s+/).find((w) => /^[A-Za-z]{4,}$/.test(w));
    expect(word, `a searchable word in "${title}"`).toBeTruthy();

    await page.goto(`/search?q=${encodeURIComponent(word)}`);
    await page.waitForLoadState('networkidle');

    // Scolta ran, could not load the index, and must leave the server page alone.
    const link = page.locator('#search-fallback .search-result h2 a', { hasText: title });
    await expect(link.first()).toBeVisible();
    await expect(link.first()).toHaveAttribute('href', alias);
    await expect(page.locator('#search-fallback')).toBeVisible();
    await expect(page.locator('#scolta-search')).toBeHidden();

    if (SHOTS && info.project.name === 'light') await page.screenshot({ path: `${SHOTS}/search-no-index.png`, fullPage: true });
  });
});
