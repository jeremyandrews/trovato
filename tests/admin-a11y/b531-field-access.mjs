// B531: the Field access tab, walked as a site builder would, with every click
// and key press counted, then captured at 1440 and 390 pixels in light and
// dark, and checked with axe. Not part of `npm test`; run by hand against a
// site seeded with `trovato generate --items 1200` and served on
// ADMIN_A11Y_BASE (default http://localhost:3199):
//
//   node b531-field-access.mjs
//
// It changes the blog type's field limits, adds the roles "editor" and "tour
// guide" and grants on the permission grid, and puts the type's settings and
// the roles back when it ends.
import { chromium } from 'playwright';
import AxeBuilder from '@axe-core/playwright';
import { execFileSync } from 'node:child_process';

const BASE = process.env.ADMIN_A11Y_BASE || 'http://localhost:3199';
const USER = process.env.ADMIN_A11Y_USER || 'gen_admin';
const PASSWORD = process.env.ADMIN_A11Y_PASSWORD || 'b531-screens-pass';
const DATABASE_URL =
  process.env.DATABASE_URL || 'postgres://trovato:trovato@localhost:5432/trovato_screens';
const OUT = '../../docs/images/admin-ux/b531';
const ACCESS = `${BASE}/admin/structure/types/blog/access`;

function psql(sql) {
  return execFileSync('psql', [DATABASE_URL, '-X', '-q', '-At', '-v', 'ON_ERROR_STOP=1'], {
    input: sql,
    encoding: 'utf8',
  }).trim();
}

// Counts what a person does: a click or tick is 1, each typed character is 1,
// a key press is 1, and opening an address is 1.
const counts = {};
let task = '';
const tally = (kind, n = 1) => {
  counts[task] ??= { clicks: 0, keys: 0, pages: 0 };
  counts[task][kind] += n;
};
const click = async (locator) => (tally('clicks'), locator.click());
const tick = async (locator) => (tally('clicks'), locator.setChecked(!(await locator.isChecked())));
const type = async (locator, text) => (tally('keys', text.length), locator.fill(text));
const open = async (page, url) => (tally('pages'), page.goto(url));

// The login form is rate limited: sign in once and reuse the session.
let session = null;
async function signIn(browser, opts = {}) {
  if (session) {
    const context = await browser.newContext({ ...opts, storageState: session });
    return { context, page: await context.newPage() };
  }
  const context = await browser.newContext(opts);
  const page = await context.newPage();
  await page.goto(`${BASE}/user/login`);
  await page.fill('#username', USER);
  await page.fill('#password', PASSWORD);
  await Promise.all([
    page.waitForURL((u) => !u.pathname.startsWith('/user/login')),
    page.click('form [type=submit]'),
  ]);
  session = await context.storageState();
  return { context, page };
}

async function shots(browser, name, url, setup) {
  for (const scheme of ['light', 'dark']) {
    for (const [label, width, height] of [
      ['1440', 1440, 900],
      ['390', 390, 844],
    ]) {
      const { context, page } = await signIn(browser, {
        viewport: { width, height },
        colorScheme: scheme,
      });
      await page.goto(url);
      if (setup) await setup(page);
      await page.screenshot({ path: `${OUT}/${name}-${label}-${scheme}.png` });
      if (label === '1440' && scheme === 'light') {
        await page.screenshot({ path: `${OUT}/${name}-full.png`, fullPage: true });
      }
      await context.close();
    }
  }
}

async function main() {
  // The cleanup below deletes these roles and grants by name, so it runs only
  // on a site that holds none of them: a run never removes what it did not add.
  const taken = psql(`SELECT (SELECT count(*) FROM roles WHERE name IN ('tour guide','editor')) + (SELECT count(*) FROM role_permissions WHERE permission LIKE '% field blog %')`);
  if (taken !== '0') {
    console.error('The roles "editor" and "tour guide" or blog field grants already exist; refusing to run.');
    process.exit(1);
  }
  const savedType = psql(`SELECT settings::text FROM item_type WHERE type='blog'`);
  const browser = await chromium.launch();
  try {
    const { context, page } = await signIn(browser, { viewport: { width: 1440, height: 900 } });
    const postId = psql(`SELECT id FROM item WHERE type='blog' AND status=1 ORDER BY created LIMIT 1`);
    const bodyWords = psql(`SELECT split_part(regexp_replace(fields->'field_body'->>'value', '<[^>]*>', '', 'g'), '.', 1) FROM item WHERE id='${postId}'`).slice(0, 40);
    // The role editors hold, made through the form (not part of a task).
    await page.goto(`${BASE}/admin/people/roles/add`);
    await page.getByLabel('Role name').fill('editor');
    await page.getByRole('button', { name: 'Create role' }).click();
    await page.waitForLoadState();

    // Task 1: hide a field from anonymous visitors.
    task = '1 hide a field from anonymous visitors';
    await open(page, ACCESS);
    await page.waitForLoadState('networkidle');
    await tick(page.getByLabel('Anyone who can see the item: see Body'));
    await tick(page.getByLabel('authenticated user: see Body'));
    await click(page.getByRole('button', { name: 'Save' }));
    await page.waitForURL(ACCESS);
    const anon = await browser.newContext();
    const anonPage = await anon.newPage();
    await anonPage.goto(`${BASE}/item/${postId}`);
    const anonSees = (await anonPage.content()).includes(bodyWords);
    await anon.close();
    await page.goto(`${BASE}/item/${postId}`);
    const memberSees = (await page.content()).includes(bodyWords);
    console.log(`task 1: signed out sees body: ${anonSees}; signed in sees body: ${memberSees}`);

    // Task 2: only editors change a field everyone can see.
    task = '2 only editors change a field';
    await open(page, ACCESS);
    await tick(page.getByLabel('Anyone who can see the item: change Body'));
    await tick(page.getByLabel('editor: see Body'));
    await tick(page.getByLabel('editor: change Body'));
    await click(page.getByRole('button', { name: 'Save' }));
    await page.waitForURL(ACCESS);
    await shots(browser, 'access-with-limits', ACCESS);

    // The refused save: change for a role that may not see.
    await page.goto(ACCESS, { waitUntil: 'networkidle' });
    await tick(page.getByLabel('Anyone who can see the item: change Tags'));
    await tick(page.getByLabel('editor: change Tags'));
    await tick(page.getByLabel('Anyone who can see the item: see Tags'));
    await click(page.getByRole('button', { name: 'Save' }));
    console.log('refused save shows summary:', await page.locator('.error-summary').count());
    await page.screenshot({ path: `${OUT}/access-refused-1440-light.png`, fullPage: true });

    // axe on the screen.
    await page.goto(ACCESS, { waitUntil: 'networkidle' });
    const result = await new AxeBuilder({ page })
      .withTags(['wcag2a', 'wcag2aa', 'wcag21a', 'wcag21aa', 'wcag22aa'])
      .analyze();
    console.log('axe violations on the Field access screen:', result.violations.length);
    for (const v of result.violations) console.log(' ', v.id, v.nodes.length);

    // Task 3: a new role gets a limited field from the grid.
    task = '3 grant a new role from the grid';
    await open(page, `${BASE}/admin/people/roles/add`);
    await type(page.getByLabel('Role name'), 'tour guide');
    await click(page.getByRole('button', { name: 'Create role' }));
    await open(page, `${BASE}/admin/people/permissions`);
    await tick(page.getByLabel('tour guide: view field blog field_body'));
    await click(page.getByRole('button', { name: 'Save permissions' }));
    await page.waitForLoadState();
    await shots(browser, 'grid-field-access', `${BASE}/admin/people/permissions`, async (p) => {
      await p.getByText('view field blog field_body').first().scrollIntoViewIfNeeded();
    });
    await shots(browser, 'post-signed-in', `${BASE}/item/${postId}`);
    for (const scheme of ['light', 'dark']) {
      for (const [label, width, height] of [
        ['1440', 1440, 900],
        ['390', 390, 844],
      ]) {
        const ctx = await browser.newContext({ viewport: { width, height }, colorScheme: scheme });
        const p = await ctx.newPage();
        await p.goto(`${BASE}/item/${postId}`);
        await p.screenshot({ path: `${OUT}/post-signed-out-${label}-${scheme}.png` });
        await ctx.close();
      }
    }
    console.log(JSON.stringify(counts, null, 2));
    await context.close();
  } finally {
    await browser.close();
    psql(`UPDATE item_type SET settings = $q$${savedType}$q$::jsonb WHERE type='blog'`);
    psql(`DELETE FROM role_permissions WHERE permission LIKE '% field blog %'`);
    psql(`DELETE FROM roles WHERE name IN ('tour guide','editor')`);
  }
}

main().catch((e) => {
  console.error(e);
  process.exit(1);
});
