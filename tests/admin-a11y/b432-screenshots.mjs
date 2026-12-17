// Screenshots for B432: undoing a whole stage publish. Against a running
// kernel with a generated site and the stages scripts/seed-stages.sh makes
// (the B430 seed). The script publishes Spring campaign from its review page
// with Overwrite on Opening hours, so the publish overwrites a Live item,
// creates the Spring sale landing page and deletes Winter sale with its URL
// alias and menu link; then it undoes that publish. Runs axe (WCAG 2.2 A and
// AA) on every screen. Not part of `npm test`; run by hand:
//
//   B432_PASSWORD=… DATABASE_URL=… node b432-screenshots.mjs
//
// DATABASE_URL is the site's: the conflict on the confirm page needs an edit
// on Live after the publish, made with psql (PSQL, default `psql`). Needs
// B432_BASE (default http://localhost:3432), B432_USER (default gen_admin)
// and B432_PASSWORD. Screenshots go to docs/screenshots/B432/. The script
// publishes and undoes, so seed again before a second run.
import { execFileSync } from 'node:child_process';
import { mkdirSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import AxeBuilder from '@axe-core/playwright';

const BASE = process.env.B432_BASE || 'http://localhost:3432';
const USER = process.env.B432_USER || 'gen_admin';
const PASSWORD = process.env.B432_PASSWORD || '';
const PSQL = process.env.PSQL || 'psql';
const DATABASE_URL = process.env.DATABASE_URL;
const OUT = process.env.B432_OUT || fileURLToPath(new URL('../../docs/screenshots/B432/', import.meta.url));
const TAGS = ['wcag2a', 'wcag2aa', 'wcag21a', 'wcag21aa', 'wcag22aa'];
// The Live page whose item, alias and menu link the publish deletes and the
// undo brings back.
const LIVE_PAGE = '/winter-sale';

async function axe(page, label) {
  const results = await new AxeBuilder({ page }).withTags(TAGS).analyze();
  for (const v of results.violations) {
    console.log(`  ${v.id}: ${v.help} (${v.nodes.length}) ${v.nodes.map((n) => n.target.join(' ')).join(', ')}`);
  }
  console.log(`axe ${label}: ${results.violations.length} violations`);
  if (results.violations.length) process.exitCode = 1;
}

async function shot(page, name) {
  // The form's actions stick to the bottom of the window; in a full page
  // capture that would put them over the middle of the page. (Set through
  // the DOM: the site's CSP refuses an injected style tag.)
  await page.evaluate(() => {
    for (const el of document.querySelectorAll('.form-actions')) el.style.position = 'static';
  });
  await page.screenshot({ path: `${OUT}${name}.png`, fullPage: true });
  console.log(`wrote ${name}.png`);
}

async function signIn(page) {
  await page.goto(`${BASE}/user/login`);
  await page.fill('#username', USER);
  await page.fill('#password', PASSWORD);
  await Promise.all([
    page.waitForURL((u) => !u.pathname.startsWith('/user/login')),
    page.click('form [type=submit]'),
  ]);
}

/** Press `button` (a submit, by its text) and wait for the next page. */
async function press(page, text) {
  await Promise.all([page.waitForLoadState('load'), page.getByRole('button', { name: text, exact: true }).click()]);
}

/** The Live page as an anonymous visitor sees it, item, alias and menu. */
async function live(browser, name) {
  const context = await browser.newContext({ viewport: { width: 1280, height: 900 } });
  const page = await context.newPage();
  const response = await page.goto(`${BASE}${LIVE_PAGE}`);
  console.log(`${LIVE_PAGE}: ${response.status()}`);
  await shot(page, name);
  await context.close();
}

async function main() {
  if (!PASSWORD) throw new Error('set B432_PASSWORD');
  if (!DATABASE_URL) throw new Error('set DATABASE_URL');
  mkdirSync(OUT, { recursive: true });
  const browser = await chromium.launch();
  const context = await browser.newContext({ viewport: { width: 1280, height: 900 } });
  const page = await context.newPage();
  await signIn(page);

  await live(browser, '05-live-before');

  // Publish Spring campaign, with Overwrite on the item edited on Live.
  await page.goto(`${BASE}/admin/content/stages`);
  const row = page.locator('tr', { has: page.locator('th', { hasText: 'Spring campaign' }) });
  await Promise.all([page.waitForLoadState('load'), row.getByRole('link', { name: /Review and publish/ }).click()]);
  await page.locator('div.stage-decision', { hasText: 'changed it on Live' }).locator('input[value=overwrite]').check();
  await press(page, 'Continue');
  await press(page, 'Publish to Live');

  // The result, with Undo this publish.
  await axe(page, 'result');
  await shot(page, '01-result-with-undo');
  await live(browser, '06-live-after');

  // The undo's confirm page: what goes back, and one button. Showing it
  // prepares nothing.
  await Promise.all([page.waitForLoadState('load'), page.getByRole('link', { name: /Undo this publish/ }).first().click()]);
  const confirm = page.url();
  await axe(page, 'undo confirm');
  await shot(page, '02-undo-confirm-clean');

  // Someone edits Opening hours on Live: the undo asks about it.
  execFileSync(PSQL, [DATABASE_URL, '-v', 'ON_ERROR_STOP=1', '-c', `
    WITH target AS (SELECT id FROM item WHERE title = 'Opening hours' AND stage_id = '0193a5a0-0000-7000-8000-000000000001'),
    rev AS (
      INSERT INTO item_revision (id, item_id, author_id, title, status, fields, created)
      SELECT gen_random_uuid(), r.item_id, r.author_id, r.title, r.status,
        jsonb_build_object('field_body', jsonb_build_object('value', '<p>Open 9 to 7 all spring. Closed on Easter Monday.</p>', 'format', 'filtered_html')),
        extract(epoch from now())::bigint + 1
      FROM item_revision r JOIN item i ON i.current_revision_id = r.id WHERE i.id = (SELECT id FROM target)
      RETURNING id, item_id, created, fields)
    UPDATE item SET current_revision_id = rev.id, changed = rev.created, fields = rev.fields FROM rev WHERE item.id = rev.item_id`]);
  // The button checks Live first and, with a decision to make, comes back
  // to the confirm page to ask it before anything changes.
  await page.goto(confirm);
  await press(page, 'Undo publish');
  await axe(page, 'undo confirm with a conflict');
  await shot(page, '03-undo-confirm-conflict');

  // Undo, Skip by default: the undo's own result page.
  await press(page, 'Undo publish');
  await axe(page, 'undo result');
  await shot(page, '04-undo-result');
  await live(browser, '07-live-after-undo');

  await browser.close();
}

main().catch((e) => {
  console.error(e);
  process.exit(1);
});
