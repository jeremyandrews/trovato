// One-off capture for B300: the AI providers page after pressing Test on a
// provider whose host never resolves, showing the result panel with its real
// message and numeric latency. Not part of `npm test`; run by hand against a
// site with an administrator:
//
//   node b300-screenshots.mjs
//
// Needs ADMIN_A11Y_BASE (default http://localhost:3199), ADMIN_A11Y_USER and
// ADMIN_A11Y_PASSWORD. The provider it adds is removed when it ends.
import { chromium } from 'playwright';

const BASE = process.env.ADMIN_A11Y_BASE || 'http://localhost:3199';
const USER = process.env.ADMIN_A11Y_USER || 'gen_admin';
const PASSWORD = process.env.ADMIN_A11Y_PASSWORD;
if (!PASSWORD) throw new Error('ADMIN_A11Y_PASSWORD is required');
const OUT = '../../docs/screenshots/B300';

const browser = await chromium.launch();
const page = await browser.newPage({ viewport: { width: 1280, height: 900 } });
await page.goto(`${BASE}/user/login`);
await page.fill('#username', USER);
await page.fill('#password', PASSWORD);
await Promise.all([page.waitForURL((u) => !u.pathname.startsWith('/user/login')), page.click('form [type=submit]')]);

const label = `Anthropic (invalid key) ${Date.now()}`;
await page.goto(`${BASE}/admin/system/ai-providers/add`);
await page.getByLabel('Label').fill(label);
await page.getByLabel('Protocol').selectOption('anthropic');
await page.getByLabel('Base URL').fill('https://provider.invalid/v1');
await page.getByLabel('API Key Environment Variable').fill('ANTHROPIC_API_KEY');
await Promise.all([
  page.waitForURL((u) => u.pathname === '/admin/system/ai-providers'),
  page.locator('form:has([name=_form_build_id]) [type=submit]').first().click(),
]);
const row = page.locator('tr', { hasText: label });
try {
  await row.locator('.js-test-connection').click();
  await page.waitForFunction(() => /^Latency: \d+ms$/.test(document.getElementById('test-latency').textContent));
  await page.locator('#test-result').screenshot({ path: `${OUT}/test-result-panel.png` });
  await page.screenshot({ path: `${OUT}/providers-page-after-test.png`, fullPage: true });
  console.log(await page.locator('#test-message').textContent(), await page.locator('#test-latency').textContent());
} finally {
  const href = await row.getByRole('link', { name: /^Delete/ }).getAttribute('href');
  await page.goto(`${BASE}${href}`);
  await Promise.all([
    page.waitForURL((u) => u.pathname === '/admin/system/ai-providers'),
    page.locator('form:has([name=_form_build_id]) [type=submit]').first().click(),
  ]);
  await browser.close();
}
