// Screenshots for B93b: the webhook admin pages, against a running kernel
// whose operator allowed the plugin one local receiver (PLUGIN_HTTP_PRIVATE_ALLOW).
// Runs axe (WCAG 2.2 A and AA) on each screen. Not part of `npm test`; run by hand:
//
//   B93b_PASSWORD=… B93b_RECEIVER=127.0.0.1:4939 node b93b-screenshots.mjs
//
// The receiver answers 200, except a path starting /flaky, which answers 503.
// Needs B93b_BASE (default http://localhost:3939) and B93b_USER (default shotadmin).
// Screenshots go to docs/screenshots/B93b/.
import { mkdirSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import AxeBuilder from '@axe-core/playwright';

const BASE = process.env.B93b_BASE || 'http://localhost:3939';
const USER = process.env.B93b_USER || 'shotadmin';
const PASSWORD = process.env.B93b_PASSWORD || '';
const RECEIVER = process.env.B93b_RECEIVER || '127.0.0.1:4939';
const OUT = process.env.B93b_OUT || fileURLToPath(new URL('../../docs/screenshots/B93b/', import.meta.url));
const TAGS = ['wcag2a', 'wcag2aa', 'wcag21a', 'wcag21aa', 'wcag22aa'];

async function axe(page, label) {
  const results = await new AxeBuilder({ page }).withTags(TAGS).analyze();
  for (const v of results.violations) {
    console.log(`  ${v.id} [${v.impact}]: ${v.help} (${v.nodes.length}) ${v.nodes.map((n) => n.target.join(' ')).join(', ')}`);
  }
  const bad = results.violations.filter((v) => v.impact === 'serious' || v.impact === 'critical');
  console.log(`axe ${label}: ${results.violations.length} violations, ${bad.length} serious or critical`);
  if (bad.length) process.exitCode = 1;
}

async function shot(page, name) {
  await page.evaluate(() => {
    for (const el of document.querySelectorAll('.form-actions')) el.style.position = 'static';
  });
  await page.screenshot({ path: `${OUT}${name}.png`, fullPage: true });
  console.log(`wrote ${name}.png`);
}

async function press(page, locator) {
  await Promise.all([page.waitForLoadState('load'), locator.click()]);
}

async function addEndpoint(page, name, path, events) {
  await page.goto(`${BASE}/admin/config/webhooks/add`);
  await page.fill('[name=name]', name);
  await page.fill('[name=url]', `http://${RECEIVER}${path}`);
  for (const e of events) await page.check(`input[name="events[]"][value="${e}"]`);
  await press(page, page.getByRole('button', { name: 'Add endpoint' }));
}

async function main() {
  if (!PASSWORD) throw new Error('set B93b_PASSWORD');
  mkdirSync(OUT, { recursive: true });
  const browser = await chromium.launch();
  const context = await browser.newContext({ viewport: { width: 1280, height: 900 } });
  const page = await context.newPage();
  await page.goto(`${BASE}/user/login`);
  await page.fill('#username', USER);
  await page.fill('#password', PASSWORD);
  await Promise.all([page.waitForURL((u) => !u.pathname.startsWith('/user/login')), page.click('form [type=submit]')]);

  // The add form with field errors: a URL the plugin could not reach, no event.
  await page.goto(`${BASE}/admin/config/webhooks/add`);
  await page.fill('[name=name]', 'Search indexer');
  await page.fill('[name=url]', 'http://example.com/hook');
  await press(page, page.getByRole('button', { name: 'Add endpoint' }));
  await shot(page, '02-add-form-field-errors');
  await axe(page, 'add form with errors');

  // Two real endpoints; the second answers 503.
  await addEndpoint(page, 'Search indexer', '/ok/indexer', ['item.insert', 'item.update']);
  await shot(page, '03-new-secret-shown-once');
  await axe(page, 'new secret');
  await addEndpoint(page, 'Flaky mirror', '/flaky/mirror', ['item.insert']);

  // Real content, so real deliveries.
  for (const title of ['Spring programme', 'Summer workshop', 'Autumn notes']) {
    await page.goto(`${BASE}/admin/content/add/page`);
    await page.fill('[name=title]', title);
    await press(page, page.getByRole('button', { name: /^(Save|Create|Publish)/ }).first());
  }
  await page.goto(`${BASE}/admin/config/webhooks`);
  await press(page, page.getByRole('button', { name: /Send test event/ }).first());
  // Cron (every 5 seconds) drains the queue.
  await page.waitForTimeout(25000);

  await page.goto(`${BASE}/admin/config/webhooks`);
  await shot(page, '01-endpoint-list');
  await axe(page, 'endpoint list');

  const flaky = page.locator('tr', { hasText: 'Flaky mirror' }).getByRole('link', { name: /Deliveries/ });
  await press(page, flaky.first());
  await shot(page, '04-delivery-log-retrying');
  await axe(page, 'delivery log (flaky)');

  await page.goto(`${BASE}/admin/config/webhooks`);
  const ok = page.locator('tr', { hasText: 'Search indexer' }).getByRole('link', { name: /Deliveries/ });
  await press(page, ok.first());
  await shot(page, '05-delivery-log-sent');
  await axe(page, 'delivery log (ok)');

  await page.goto(`${BASE}/admin/config/webhooks`);
  await press(page, page.getByRole('link', { name: /^Edit/ }).first());
  await shot(page, '06-edit-form');
  await axe(page, 'edit form');

  // The secrets shown above are real: delete every endpoint this run made, which ends them.
  for (const name of ['Search indexer', 'Flaky mirror']) {
    await page.goto(`${BASE}/admin/config/webhooks`);
    const row = page.locator('tr', { hasText: name }).first();
    await press(page, row.getByRole('link', { name: /^Delete/ }));
    await press(page, page.getByRole('button', { name: 'Delete' }));
  }
  await browser.close();
}

main().catch((e) => {
  console.error(e);
  process.exit(1);
});
