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
// age it sets on the policy page.
import { chromium } from 'playwright';
import { execFileSync } from 'node:child_process';

const BASE = process.env.ADMIN_A11Y_BASE || 'http://localhost:3199';
const USER = process.env.ADMIN_A11Y_USER || 'gen_admin';
const PASSWORD = process.env.ADMIN_A11Y_PASSWORD || 'ScreenshotAdmin123';
const MEMBER = process.env.ADMIN_A11Y_MEMBER || 'gen_user_1';
const DATABASE_URL =
  process.env.DATABASE_URL || 'postgres://trovato:trovato@localhost:5432/trovato_screens';
const OUT = '../../docs/screenshots/B351';

function psql(sql) {
  execFileSync('psql', [DATABASE_URL, '-c', sql], { stdio: 'inherit' });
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
  // The one account this script finds "expired": its password predates the
  // maximum age the policy page is about to set, by a comfortable margin.
  psql(
    `UPDATE users SET pass_changed = NOW() - INTERVAL '100 days' WHERE name = '${MEMBER}'`,
  );

  const browser = await chromium.launch();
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

  // 2. A refused password on the change form, showing the policy message
  // (minimum 16, and a required uppercase letter and digit).
  // `current_password` is also a field on the profile form above it, so the
  // selector is scoped to this form: the bare id matches whichever of the
  // two forms the DOM lists first.
  await page.goto(`${BASE}/user/profile`);
  const changeForm = page.locator('form#user_password_change');
  await changeForm.locator('#current_password').fill(PASSWORD);
  // 14 characters: past the form's own client-side `minlength` (12, the
  // site-wide floor the template still hints at) so the browser lets the
  // submission through, but short of the 16 this policy now asks for, so
  // the refusal is the server's.
  await changeForm.locator('#new_password').fill('shortpassword1');
  await changeForm.locator('#confirm_password').fill('shortpassword1');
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

  await browser.close();

  // Put the policy back off, so the seeded site is not left mid-experiment.
  psql(`DELETE FROM site_config WHERE key LIKE 'password_%'`);
  psql(`UPDATE users SET pass_changed = NOW() WHERE name = '${MEMBER}'`);
}

main().catch((err) => {
  console.error(err);
  process.exit(1);
});
