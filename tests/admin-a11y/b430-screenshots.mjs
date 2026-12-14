// Screenshots for B430: the stage review and publish screens, against a
// running kernel with a generated site and the two stages
// scripts/seed-stages.sh makes (Spring campaign, with one of every kind of
// change and conflict, Summer launch, and the empty Autumn ideas). Runs axe
// (WCAG 2.2 A and AA) on every screen, the confirm page included, which the
// route crawl of `npm test` cannot reach (it is a POST). Not part of
// `npm test`; run by hand:
//
//   B430_PASSWORD=… DATABASE_URL=… node b430-screenshots.mjs
//
// DATABASE_URL is the site's: the stale notice needs an edit on Live after
// the review, made with psql (PSQL, default `psql`). Needs B430_BASE (default
// http://localhost:3430), B430_USER (default gen_admin) and B430_PASSWORD.
// Screenshots go to docs/screenshots/B430/. The script publishes Spring
// campaign, so seed again before a second run.
import { execFileSync } from 'node:child_process';
import { mkdirSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import AxeBuilder from '@axe-core/playwright';

const BASE = process.env.B430_BASE || 'http://localhost:3430';
const USER = process.env.B430_USER || 'gen_admin';
const PASSWORD = process.env.B430_PASSWORD || '';
const PSQL = process.env.PSQL || 'psql';
const DATABASE_URL = process.env.DATABASE_URL;
const OUT = process.env.B430_OUT || fileURLToPath(new URL('../../docs/screenshots/B430/', import.meta.url));
const TAGS = ['wcag2a', 'wcag2aa', 'wcag21a', 'wcag21aa', 'wcag22aa'];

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
  // capture that would put them over the middle of the page.
  // (Set through the DOM: the site's CSP refuses an injected style tag.)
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

/** The review page of the stage labelled `label`, from the stages list. */
async function openStage(page, label) {
  await page.goto(`${BASE}/admin/content/stages`);
  const row = page.locator('tr', { has: page.locator('th', { hasText: label }) });
  await Promise.all([page.waitForLoadState('load'), row.getByRole('link', { name: /Review and publish/ }).click()]);
  return page.url();
}

/** Press `button` (a submit, by its text) and wait for the next page. */
async function press(page, text) {
  await Promise.all([page.waitForLoadState('load'), page.getByRole('button', { name: text, exact: true }).click()]);
}

async function main() {
  if (!PASSWORD) throw new Error('set B430_PASSWORD');
  if (!DATABASE_URL) throw new Error('set DATABASE_URL');
  mkdirSync(OUT, { recursive: true });
  const browser = await chromium.launch();
  const context = await browser.newContext({ viewport: { width: 1280, height: 900 } });
  const page = await context.newPage();
  await signIn(page);

  // The stages list.
  await page.goto(`${BASE}/admin/content/stages`);
  await axe(page, 'stages list');
  await shot(page, '01-stages-list');

  // The review page, every section populated.
  const review = await openStage(page, 'Spring campaign');
  await axe(page, 'review');
  await shot(page, '02-review');

  // One conflict up close.
  const conflict = page.locator('div.stage-decision').first();
  await conflict.screenshot({ path: `${OUT}03-conflict.png` });
  console.log('wrote 03-conflict.png');

  // Compare: the first changed item's.
  await page.locator('a', { hasText: 'Compare with Live' }).first().click();
  await page.waitForLoadState('load');
  await axe(page, 'compare');
  await shot(page, '06-compare');

  // The discard confirmation of the staged new item.
  await page.goto(review);
  const entry = page.locator('li', { hasText: 'Spring sale landing page' }).first();
  await entry.getByRole('link', { name: /Discard/ }).click();
  await page.waitForLoadState('load');
  await axe(page, 'discard');
  await shot(page, '08-discard-confirm');

  // The review page on a phone.
  const phone = await browser.newContext({ viewport: { width: 390, height: 844 }, storageState: await context.storageState() });
  const small = await phone.newPage();
  await small.goto(review);
  await axe(small, 'review at 390');
  await shot(small, '09-review-390');
  await phone.close();

  // An empty stage: the one empty state, labelled as such.
  await openStage(page, 'Autumn ideas');
  await axe(page, 'nothing to publish');
  await shot(page, '10-nothing-to-publish');

  // Confirm, with one Overwrite (the item edited on Live).
  await page.goto(review);
  await page.locator('div.stage-decision', { hasText: 'changed it on Live' }).locator('input[value=overwrite]').check();
  await press(page, 'Continue');
  await axe(page, 'confirm');
  await shot(page, '04-confirm-overwrite');

  // Someone edits Live meanwhile: the publish goes back to the review.
  execFileSync(PSQL, [DATABASE_URL, '-v', 'ON_ERROR_STOP=1', '-c', `
    WITH target AS (SELECT id FROM item WHERE title = 'Opening hours' AND stage_id = '0193a5a0-0000-7000-8000-000000000001'),
    rev AS (
      INSERT INTO item_revision (id, item_id, author_id, title, status, fields, created)
      SELECT gen_random_uuid(), r.item_id, r.author_id, r.title, r.status, r.fields, extract(epoch from now())::bigint
      FROM item_revision r JOIN item i ON i.current_revision_id = r.id WHERE i.id = (SELECT id FROM target)
      RETURNING id, item_id, created)
    UPDATE item SET current_revision_id = rev.id, changed = rev.created FROM rev WHERE item.id = rev.item_id`]);
  await press(page, 'Publish to Live');
  await axe(page, 'stale notice');
  await shot(page, '07-stale-notice');

  // Review again (the choices kept), confirm and publish: the result.
  await press(page, 'Continue');
  await press(page, 'Publish to Live');
  await axe(page, 'result');
  await shot(page, '05-result');

  // The overwritten item, Live before the publish against after.
  await page.getByRole('link', { name: /Compare Live before and after/ }).first().click();
  await page.waitForLoadState();
  await axe(page, 'result compare');
  await shot(page, '11-result-compare');

  await browser.close();
}

main().catch((e) => {
  console.error(e);
  process.exit(1);
});
