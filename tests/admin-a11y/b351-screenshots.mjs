// One-off capture for B351: the password policy settings page with values
// set, a refused password on the change form showing the policy message,
// and the forced change password page after an expired password login.
// Not part of `npm test` or `npm run screenshots`; run by hand against a
// site seeded with `trovato generate --users 20 --items 50`:
//
//   node b351-screenshots.mjs
//
// Needs ADMIN_A11Y_BASE (default http://localhost:3199), ADMIN_A11Y_USER
// and ADMIN_A11Y_PASSWORD for the generated administrator, and
// ADMIN_A11Y_MEMBER for one generated member whose password this script
// backdates (directly against the database, via psql) past the maximum
// age it sets on the policy page. The policy setting and that member's
// pass_changed are put back as they were when it ends, whether or not the
// capture succeeded.
import { chromium } from 'playwright';
import { execFileSync } from 'node:child_process';

const BASE = process.env.ADMIN_A11Y_BASE || 'http://localhost:3199';
const USER = process.env.ADMIN_A11Y_USER || 'gen_admin';
const PASSWORD = process.env.ADMIN_A11Y_PASSWORD || 'ScreenshotAdmin123';
const MEMBER = process.env.ADMIN_A11Y_MEMBER || 'gen_user_1';
const DATABASE_URL =
  process.env.DATABASE_URL || 'postgres://trovato:trovato@localhost:5432/trovato_screens';
const OUT = '../../docs/screenshots/B351';

// Run `sql` through psql with `vars` bound as psql variables, so a value is
// only ever quoted by psql itself (`:'name'`), never pasted into the SQL.
// The script goes in on stdin: psql interpolates variables there, and not in
// a `-c` command. Returns what the last statement printed, unaligned.
function psql(sql, vars = {}) {
  const args = [DATABASE_URL, '-X', '-q', '-At', '-v', 'ON_ERROR_STOP=1'];
  for (const [name, value] of Object.entries(vars)) {
    args.push('-v', `${name}=${value}`);
  }
  return execFileSync('psql', args, { input: sql, encoding: 'utf8' }).trim();
}

async function login(page, username, password) {
  await page.goto(`${BASE}/user/login`);
  await page.fill('#username', username);
  await page.fill('#password', password);
  await Promise.all([
    page.waitForURL((u) => !u.pathname.startsWith('/user/login')),
    page.click('form [type=submit]'),
  ]);
}

async function main() {
  // What this script changes, as it is now, so it can be put back exactly
  // however the capture ends.
  const savedPolicy = psql(
    `SELECT COALESCE((SELECT value::text FROM site_config WHERE key = 'password_policy'), '')`,
  );
  const savedPassChanged = psql(
    `SELECT COALESCE(pass_changed::text, '') FROM users WHERE name = :'member'`,
    { member: MEMBER },
  );

  try {
    await capture();
  } finally {
    if (savedPolicy === '') {
      psql(`DELETE FROM site_config WHERE key = 'password_policy'`);
    } else {
      psql(
        `UPDATE site_config SET value = :'policy'::jsonb, updated = NOW() WHERE key = 'password_policy'`,
        { policy: savedPolicy },
      );
    }
    psql(
      `UPDATE users SET pass_changed = NULLIF(:'old', '')::timestamptz WHERE name = :'member'`,
      { old: savedPassChanged, member: MEMBER },
    );
    // The running server keeps site settings in memory; restart it (or wait
    // for its config cache to expire) to see the restored policy.
  }
}

async function capture() {
  // The one account this script finds "expired": its password predates the
  // maximum age the policy page is about to set, by a comfortable margin.
  psql(
    `UPDATE users SET pass_changed = NOW() - INTERVAL '100 days' WHERE name = :'member'`,
    { member: MEMBER },
  );

  const browser = await chromium.launch();
  try {
    const page = await browser.newPage({ viewport: { width: 1280, height: 900 } });

    // 1. The security settings page, with values set.
    await login(page, USER, PASSWORD);
    await page.goto(`${BASE}/admin/config/people/security`);
    await page.fill('#min_length', '16');
    await page.check('#require_uppercase');
    await page.check('#require_digit');
    await page.fill('#max_age_days', '90');
    await Promise.all([
      page.waitForURL('**/admin/config/people/security'),
      page.click('form#password_policy_form [type=submit]'),
    ]);
    await page.screenshot({ path: `${OUT}/01-security-settings.png`, fullPage: true });
    console.log('Saved 01-security-settings.png');

    // 2. A refused password on the change form, showing the policy message.
    // `current_password` is also a field on the profile form above it, so
    // the selector is scoped to this form: the bare id matches whichever of
    // the two forms the DOM lists first.
    await page.goto(`${BASE}/user/profile`);
    const changeForm = page.locator('form#user_password_change');
    await changeForm.locator('#current_password').fill(PASSWORD);
    // Long enough for the field's `minlength` (the policy's 16), so the
    // browser lets it through, but with no uppercase letter or digit, so the
    // refusal is the server's, naming the rule it broke.
    await changeForm.locator('#new_password').fill('onlylowercaseletters');
    await changeForm.locator('#confirm_password').fill('onlylowercaseletters');
    await Promise.all([
      page.waitForLoadState('networkidle'),
      changeForm.locator('[type=submit]').click(),
    ]);
    await page.locator('.form__errors').first().waitFor({ timeout: 10_000 });
    await page.screenshot({ path: `${OUT}/02-refused-password.png`, fullPage: true });
    console.log('Saved 02-refused-password.png');

    // 3. The forced change password page after an expired password login:
    // sign out of the administrator session first.
    await page.goto(`${BASE}/user/profile`);
    await Promise.all([
      page.waitForURL('**/user/login'),
      page.click('button[form="site_logout_form"]'),
    ]);
    await login(page, MEMBER, PASSWORD);
    await page.screenshot({ path: `${OUT}/03-forced-password-change.png`, fullPage: true });
    console.log('Saved 03-forced-password-change.png');
  } finally {
    await browser.close();
  }
}

main().catch((err) => {
  console.error(err);
  process.exit(1);
});
