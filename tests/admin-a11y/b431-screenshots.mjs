// Screenshots for B431: editing in a stage. The stage indicator and switcher
// on an admin page, the preview banner on a front end page, the three edit
// form notices, the message after a save in a stage, and the content list
// with its Stage column, the Changed in stage filter and a conflict marker.
// Against a running kernel with a generated site and the stages
// scripts/seed-stages.sh makes (the B430 seed: Spring campaign holds an edit
// of Opening hours that Live changed since, an edit of About the shop that
// Summer launch also edits, and the deletion of Winter sale). Runs axe (WCAG
// 2.2 A and AA) on every screen. Not part of `npm test`; run by hand:
//
//   B431_PASSWORD=… node b431-screenshots.mjs
//
// Needs B431_BASE (default http://localhost:3431), B431_USER (default
// gen_admin) and B431_PASSWORD. Screenshots go to docs/screenshots/B431/.
// The script saves one edit in Spring campaign (Delivery), so seed again
// before a second run.
import { mkdirSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import AxeBuilder from '@axe-core/playwright';

const BASE = process.env.B431_BASE || 'http://localhost:3431';
const USER = process.env.B431_USER || 'gen_admin';
const PASSWORD = process.env.B431_PASSWORD || '';
const OUT = process.env.B431_OUT || fileURLToPath(new URL('../../docs/screenshots/B431/', import.meta.url));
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

/** Switch stage with the indicator's own form, as a person does. */
async function switchTo(page, label) {
  await page.selectOption('#stage_switch_form select[name=stage_id]', { label });
  await Promise.all([
    page.waitForLoadState('load'),
    page.locator('#stage_switch_form').getByRole('button', { name: 'Switch' }).click(),
  ]);
}

/** The id of the item titled `title`, from the content list. */
async function itemId(page, title) {
  await page.goto(`${BASE}/admin/content?q=${encodeURIComponent(title)}`);
  const href = await page.locator('tbody th a', { hasText: title }).first().getAttribute('href');
  const id = href.match(/[0-9a-f-]{36}/)[0];
  return id;
}

async function main() {
  if (!PASSWORD) throw new Error('set B431_PASSWORD');
  mkdirSync(OUT, { recursive: true });
  const browser = await chromium.launch();
  const context = await browser.newContext({ viewport: { width: 1280, height: 900 } });
  const page = await context.newPage();
  await signIn(page);

  const hours = await itemId(page, 'Opening hours');
  const about = await itemId(page, 'About the shop');
  const delivery = await itemId(page, 'Delivery');

  // On Live.
  await page.goto(`${BASE}/admin`);
  await axe(page, 'indicator on Live');
  await shot(page, '02-indicator-live');

  // The switcher, its stages shown: a native select's popup is drawn by the
  // browser, not the page, and is in no screenshot, so it is opened as a
  // list box for the picture.
  await page.evaluate(() => {
    const select = document.querySelector('#stage_switch_form select[name=stage_id]');
    select.size = select.options.length;
  });
  await page.locator('#stage_switch_form select[name=stage_id]').focus();
  await page.screenshot({ path: `${OUT}03-switcher-open.png`, fullPage: true });
  console.log('wrote 03-switcher-open.png');

  // In Spring campaign, by the form.
  await page.goto(`${BASE}/admin`);
  await switchTo(page, 'Spring campaign');
  await axe(page, 'indicator in a stage');
  await shot(page, '01-indicator-stage');

  // A front end page previewed in the stage.
  await page.goto(`${BASE}/item/${hours}`);
  await axe(page, 'preview banner');
  await shot(page, '04-preview-banner');

  // The edit form in the stage: Live changed after the stage's edit.
  await page.goto(`${BASE}/admin/content/${hours}/edit`);
  await axe(page, 'notice: Live modified');
  await shot(page, '05-notice-live-modified');

  // The edit form in the stage: another stage changes it too.
  await page.goto(`${BASE}/admin/content/${about}/edit`);
  await axe(page, 'notice: also in another stage');
  await shot(page, '06-notice-also-in-stage');

  // A save in the stage, and where it lands.
  await page.goto(`${BASE}/admin/content/${delivery}/edit`);
  await Promise.all([
    page.waitForLoadState('load'),
    page.locator('form[id^=item_edit_] [name=op]').click(),
  ]);
  await axe(page, 'after a save in a stage');
  await shot(page, '08-saved-flash');

  // The content list, filtered by the stage.
  await page.goto(`${BASE}/admin/content`);
  await page.selectOption('#changed_in, select[name=changed_in]', { label: 'Spring campaign' });
  await Promise.all([
    page.waitForLoadState('load'),
    page.locator('form', { has: page.locator('select[name=changed_in]') }).locator('[type=submit]').first().click(),
  ]);
  await axe(page, 'content list');
  await shot(page, '09-content-list-stage');

  // On Live: the edit form of an item two stages change.
  await page.goto(`${BASE}/admin`);
  await switchTo(page, 'Live');
  await page.goto(`${BASE}/admin/content/${about}/edit`);
  await axe(page, 'notice: on Live');
  await shot(page, '07-notice-on-live');

  await browser.close();
}

main().catch((e) => {
  console.error(e);
  process.exit(1);
});
