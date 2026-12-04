// The B298 browser run: join, request and approve through a real browser,
// then the review screenshots, against a site seeded by
//
//   cargo test -p trovato-kernel --test group_screenshot_seed -- --ignored
//
// with `trovato plugin enable trovato_groups` and `trovato serve` running on
// ADMIN_A11Y_BASE (default http://localhost:3199). Run by hand, not part of
// `npm test`:
//
//   node b298-screenshots.mjs
//
// Every step asserts what it sees, so a failure stops the run with the page
// it was on. The screenshots go to docs/screenshots/B298/.
import { createRequire } from 'node:module';
import fs from 'node:fs';

const require = createRequire(
  `${process.env.PLAYWRIGHT_MODULES_DIR || '/usr/local/node/lib/node_modules'}/x.js`,
);
const { chromium } = require('playwright');

const BASE = process.env.ADMIN_A11Y_BASE || 'http://localhost:3199';
const PASSWORD = process.env.B298_PASSWORD || 'ScreenshotPass123!';
const OUT = '../../docs/screenshots/B298';
fs.mkdirSync(OUT, { recursive: true });

const browser = await chromium.launch();

function check(condition, message) {
  if (!condition) throw new Error(`check failed: ${message}`);
}

async function signedIn(name) {
  const context = await browser.newContext({ viewport: { width: 1280, height: 900 }, javaScriptEnabled: false });
  const page = await context.newPage();
  await page.goto(`${BASE}/user/login`);
  await page.fill('#username', name);
  await page.fill('#password', PASSWORD);
  await Promise.all([
    page.waitForURL((u) => !u.pathname.startsWith('/user/login')),
    page.click('form [type=submit]'),
  ]);
  return page;
}

async function groupLink(page, title) {
  await page.goto(`${BASE}/groups`);
  const href = await page.getByRole('link', { name: title, exact: true }).first().getAttribute('href');
  check(href, `the directory lists ${title}`);
  return href;
}

// Dana leaves, or withdraws from, the two groups this script joins.
async function restore(page) {
  for (const title of ['Garden Volunteers', 'Film Society']) {
    const href = await groupLink(page, title);
    await page.goto(`${BASE}${href}`);
    for (const name of ['Leave this group', 'Withdraw your request']) {
      const button = page.getByRole('button', { name });
      if (await button.count()) {
        await button.click();
        await page.waitForURL(`${BASE}${href}`);
      }
    }
  }
}

async function shot(page, name, options = {}) {
  await page.screenshot({ path: `${OUT}/${name}.png`, ...options });
}

try {
  // The directory, as a visitor with no account would see it.
  const anon = await (await browser.newContext({ viewport: { width: 1280, height: 900 }, javaScriptEnabled: false })).newPage();
  await anon.goto(`${BASE}/groups`);
  check((await anon.textContent('body')).includes('Rust Reading Circle'), 'directory lists a team');
  check(!(await anon.textContent('body')).includes('Finance Board'), 'the private board is not listed');
  await shot(anon, 'directory');

  // Join an open group, with the button, without JavaScript.
  const dana = await signedIn('dana');
  // Leave what an earlier run left, so the seed's memberships are the start.
  await restore(dana);
  const garden = await groupLink(dana, 'Garden Volunteers');
  await dana.goto(`${BASE}${garden}`);
  check((await dana.textContent('body')).includes('4 members'), 'the seed has 4 members');
  await dana.getByRole('button', { name: 'Join this group' }).click();
  await dana.waitForURL(`${BASE}${garden}`);
  check(await dana.getByRole('button', { name: 'Leave this group' }).isVisible(), 'dana is now a member');
  check((await dana.textContent('body')).includes('5 members'), 'the count follows the join');

  // Ask to join a request group.
  const film = await groupLink(dana, 'Film Society');
  await dana.goto(`${BASE}${film}`);
  await dana.getByRole('button', { name: 'Ask to join' }).click();
  await dana.waitForURL(`${BASE}${film}`);
  check((await dana.textContent('body')).includes('waiting for approval'), 'the request is pending');
  check((await dana.textContent('body')).includes('2 members'), 'a pending member is not counted');

  // The group's manager sees both requests and approves dana's.
  const greta = await signedIn('greta');
  await greta.goto(`${BASE}${film}/members`);
  const rows = greta.locator('table.group-members tbody tr');
  check((await rows.count()) === 4, 'creator, alice, and two requests');
  await shot(greta, 'request-pending-members-tab', { fullPage: true });
  const danaRow = rows.filter({ hasText: 'dana' });
  check((await danaRow.textContent()).includes('pending'), "dana's row says pending");
  await danaRow.getByRole('button', { name: 'Approve' }).click();
  await greta.waitForURL(`${BASE}${film}/members`);
  check((await greta.locator('table.group-members tbody tr').filter({ hasText: 'dana' }).textContent()).includes('active'), "dana's row says active");
  await shot(greta, 'request-approved-members-tab', { fullPage: true });
  await dana.goto(`${BASE}${film}`);
  check(await dana.getByRole('button', { name: 'Leave this group' }).isVisible(), 'dana was approved');
  check((await dana.textContent('body')).includes('3 members'), 'the approval is counted');

  // The full group page and its tabs, as the circle's creator.
  const alice = await signedIn('alice');
  const circle = await groupLink(alice, 'Rust Reading Circle');
  await alice.goto(`${BASE}${circle}`);
  await shot(alice, 'group-page-full', { fullPage: true });
  await alice.goto(`${BASE}${circle}/members`);
  await shot(alice, 'members-tab');
  await alice.goto(`${BASE}${circle}/content`);
  check((await alice.textContent('body')).includes('Notes: ownership and borrowing'), 'real content is listed');
  await shot(alice, 'content-tab');

  // An invitation, on My groups.
  await alice.goto(`${BASE}/my-groups`);
  check((await alice.textContent('body')).includes('Invitations (1)'), 'alice has one invitation');
  await shot(alice, 'my-groups-invitation');

  // Roles admin.
  const admin = await signedIn('seed_admin');
  await admin.goto(`${BASE}/admin/structure/group-types`);
  await shot(admin, 'group-types-admin');
  await admin.goto(`${BASE}/admin/structure/group-types/team/roles`);
  check((await admin.textContent('body')).includes('What each role may do'), 'the roles screen');
  await shot(admin, 'roles-admin', { fullPage: true });

  // Put the seed back: dana belongs to neither group.
  await restore(dana);

  console.log('browser run passed');
} finally {
  await browser.close();
}
