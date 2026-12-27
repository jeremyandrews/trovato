// Screenshots for B400f: undoing a publish whose page has an alias edited on
// Live since. Against a running kernel with a generated site and the stages
// scripts/seed-stages.sh makes (the B430 seed). The script publishes Spring
// campaign, which creates the Spring sale landing page with its alias and menu
// link, edits the alias on Live, and undoes the publish: Skip keeps the alias,
// so the page it leads to stays too. Runs axe (WCAG 2.2 A and AA) on every
// screen. Not part of `npm test`; run by hand:
//
//   B400F_PASSWORD=... DATABASE_URL=... node b400f-screenshots.mjs
//
// DATABASE_URL is the site's: the edit on Live is made with psql (PSQL,
// default `psql`). Needs B400F_BASE (default http://localhost:3400),
// B400F_USER (default gen_admin) and B400F_PASSWORD. Screenshots go to
// docs/screenshots/b400f/. The script publishes and undoes, so seed again
// before a second run.
import { execFileSync } from 'node:child_process';
import { mkdirSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import AxeBuilder from '@axe-core/playwright';

const BASE = process.env.B400F_BASE || 'http://localhost:3400';
const USER = process.env.B400F_USER || 'gen_admin';
const PASSWORD = process.env.B400F_PASSWORD || '';
const PSQL = process.env.PSQL || 'psql';
const DATABASE_URL = process.env.DATABASE_URL;
const OUT = process.env.B400F_OUT || fileURLToPath(new URL('../../docs/screenshots/b400f/', import.meta.url));
const TAGS = ['wcag2a', 'wcag2aa', 'wcag21a', 'wcag21aa', 'wcag22aa'];
// The page the publish creates, at the address its alias has after the edit.
const LIVE_PAGE = '/spring-sale-tools';
const LIVE = '0193a5a0-0000-7000-8000-000000000001';

/** Run `statement` with psql and answer what it prints. The connection goes
 * through the environment: an argument shows in the process list, and in the
 * error of a command that fails. */
function sql(statement) {
  const { hostname, port, username, password, pathname, searchParams } = new URL(DATABASE_URL);
  const env = {
    ...process.env,
    PGHOST: decodeURIComponent(hostname),
    PGPORT: port || '5432',
    PGUSER: decodeURIComponent(username),
    PGPASSWORD: decodeURIComponent(password),
    PGDATABASE: decodeURIComponent(pathname.slice(1)),
  };
  if (searchParams.get('sslmode')) env.PGSSLMODE = searchParams.get('sslmode');
  delete env.DATABASE_URL;
  return execFileSync(PSQL, ['-X', '-v', 'ON_ERROR_STOP=1', '-qAt', '-c', statement], { env, encoding: 'utf8' });
}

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
  if (!PASSWORD) throw new Error('set B400F_PASSWORD');
  if (!DATABASE_URL) throw new Error('set DATABASE_URL');
  mkdirSync(OUT, { recursive: true });
  const browser = await chromium.launch();
  const context = await browser.newContext({ viewport: { width: 1280, height: 900 } });
  const page = await context.newPage();
  await signIn(page);

  // Publish Spring campaign, with Overwrite on the item edited on Live.
  await page.goto(`${BASE}/admin/content/stages`);
  const row = page.locator('tr', { has: page.locator('th', { hasText: 'Spring campaign' }) });
  await Promise.all([page.waitForLoadState('load'), row.getByRole('link', { name: /Review and publish/ }).click()]);
  await page.locator('div.stage-decision', { hasText: 'changed it on Live' }).locator('input[value=overwrite]').check();
  await press(page, 'Continue');
  await press(page, 'Publish to Live');
  await Promise.all([page.waitForLoadState('load'), page.getByRole('link', { name: /Undo this publish/ }).first().click()]);
  const confirm = page.url();

  // Someone moves the new page's alias on Live. Skip is the default, and the
  // confirm page says the page stays with it.
  const found = sql(`SELECT id FROM url_alias WHERE alias = '/spring-sale' AND stage_id = '${LIVE}'`).split('\n').filter(Boolean);
  // One alias of one site: on a database with more, another site's would move too.
  if (found.length !== 1) throw new Error(`expected one Live alias /spring-sale, found ${found.length}`);
  sql(`UPDATE url_alias SET alias = '${LIVE_PAGE}' WHERE id = '${found[0]}'`);
  await page.goto(confirm);
  await press(page, 'Undo publish');
  await axe(page, 'undo confirm, alias edited');
  await shot(page, '01-undo-confirm-alias-edited');

  // Overwrite for the page alone does not take the alias Skip keeps.
  await page.locator('div.stage-decision', { hasText: 'Spring sale landing page' }).first().locator('input[value=overwrite]').check();
  await press(page, 'Undo publish');
  await axe(page, 'undo with Overwrite for the page');
  await shot(page, '02-undo-result-page-kept');
  await live(browser, '03-live-after-undo');

  await browser.close();
}

main().catch((e) => {
  console.error(e);
  process.exit(1);
});
