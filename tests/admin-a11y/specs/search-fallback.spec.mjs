// BL-100: a site with no usable Pagefind index still shows the visitor the results
// the server found: Scolta fails to load the index and the page moves to engine=server.
// The spec answers the index address with a 404, so the check holds wherever it runs.
//
// Checks what is rendered and visible, not the HTML string.
import { test, expect } from '@playwright/test';
import { withAliasedItem } from './helpers.mjs';

const SHOTS = process.env.B377_SHOTS;
const ALIAS = '/b377-search-alias-check';

test('with no search index the server results are visible and link by alias', async ({ page }, info) => {
  const route = (r) => r.fulfill({ status: 404, body: 'not found' });

  await withAliasedItem(page, ALIAS, async ({ title, alias, visitor }) => {
    // A word that belongs to this item: the seeded titles read "Post 7: linen juniper summit".
    const word = title.split(/\s+/).filter((w) => /^[A-Za-z]{4,}$/.test(w)).sort((a, b) => b.length - a.length)[0];
    expect(word, `a searchable word in "${title}"`).toBeTruthy();

    await visitor.route('**/pagefind/**', route);
    await visitor.goto(`/search?q=${encodeURIComponent(word)}`);

    // Either the server rendered its own results straight away (no index
    // bundle), or Scolta failed to load the index and the page moved to the
    // server engine. Both end on the same visible results.
    const link = visitor.locator('#search-fallback .search-results .lens--search_result a', { hasText: title });
    await expect(link.first()).toBeVisible({ timeout: 30000 });
    await expect(link.first()).toHaveAttribute('href', alias);
    await expect(visitor.locator('#scolta-search')).toHaveCount(0);

    if (SHOTS && info.project.name === 'light') await visitor.screenshot({ path: `${SHOTS}/search-no-index.png`, fullPage: true });
  });
});
