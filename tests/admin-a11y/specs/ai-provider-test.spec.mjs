// The Test button on /admin/system/ai-providers (B300): pressing it runs the
// connection test and shows its real result and a numeric latency, never an
// extractor refusal or "undefinedms". The script used to post a multipart
// FormData body to a route that reads a urlencoded form, and it re-posted a
// spent CSRF token on a second press.
//
// The seeded site has no provider, so the spec adds one pointing at a host name
// that never resolves, so the test fails fast with the provider's own
// message (a CSRF, lookup or extractor refusal reads differently, and is
// refused here), and removes it afterwards.
// Light mode only: the behaviour does not change with the mode.
import { test, expect } from '@playwright/test';

const NOT_A_RESULT = /CSRF|Provider not found|Failed to load|Invalid request|undefined|Testing connection/;

test.describe('AI provider Test button', () => {

  test('shows the real result with a numeric latency, on every press', async ({ page }) => {
    test.skip(test.info().project.name !== 'light', 'behaviour, not appearance');
    const label = `B300 provider ${Date.now()}`;
    await page.goto('/admin/system/ai-providers/add');
    await page.getByLabel('Label').fill(label);
    await page.getByLabel('Protocol').selectOption('anthropic');
    await page.getByLabel('Base URL').fill('https://provider.invalid/v1');
    await page.getByLabel('API Key Environment Variable').fill('TROVATO_B300_KEY_UNSET');
    await Promise.all([
      page.waitForURL((u) => u.pathname === '/admin/system/ai-providers'),
      page.locator('form:has([name=_form_build_id]) [type=submit]').first().click(),
    ]);

    const row = page.locator('tr', { hasText: label });
    try {
      // Pressed twice on one page load: the second press must not meet the
      // first one's spent token.
      for (let press = 1; press <= 2; press += 1) {
        const posted = page.waitForRequest((r) => r.method() === 'POST' && r.url().endsWith('/test'));
        await page.locator('#test-latency').evaluate((el) => { el.textContent = ''; });
        await row.locator('.js-test-connection').click();
        const request = await posted;
        expect(request.headers()['content-type']).toContain('application/x-www-form-urlencoded');

        await expect(page.locator('#test-latency')).toHaveText(/^Latency: \d+ms$/, { timeout: 30_000 });
        await expect(page.locator('#test-message')).not.toHaveText(NOT_A_RESULT);
        await expect(page.locator('#test-message')).not.toHaveText('');
      }
    } finally {
      const href = await row.getByRole('link', { name: /^Delete/ }).getAttribute('href');
      await page.goto(href);
      await Promise.all([
        page.waitForURL((u) => u.pathname === '/admin/system/ai-providers'),
        page.locator('form:has([name=_form_build_id]) [type=submit]').first().click(),
      ]);
    }
  });
});
