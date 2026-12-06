// The Test button on /admin/system/ai-providers (B300): pressing it runs the
// connection test and shows its real result and a numeric latency, never an
// extractor refusal or "undefinedms". The script used to post a multipart
// FormData body to a route that reads a urlencoded form.
//
// The seeded site has no provider, so the spec adds one pointing at a host name
// that never resolves (the test then fails fast, with a real message and a
// latency) and removes it afterwards. Light mode only: the behaviour does
// not change with the mode.
import { test, expect } from '@playwright/test';

test.describe('AI provider Test button', () => {

  test('shows a real result with a numeric latency', async ({ page }) => {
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
      const requests = [];
      page.on('request', (r) => requests.push(r));
      await row.locator('.js-test-connection').click();

      const latency = page.locator('#test-latency');
      await expect(latency).toHaveText(/^Latency: \d+ms$/, { timeout: 30_000 });
      const message = page.locator('#test-message');
      await expect(message).not.toHaveText(/undefined|Invalid request|Testing connection/);
      await expect(message).not.toBeEmpty();

      const post = requests.find((r) => r.url().endsWith('/test'));
      expect(post.headers()['content-type']).toContain('application/x-www-form-urlencoded');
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
