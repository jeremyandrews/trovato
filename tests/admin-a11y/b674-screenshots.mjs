// One-off capture and walk through for B674: adding a passkey or an app asks
// for the proof the account gives. Not part of `npm test` or `npm run
// screenshots`; run by hand against a site seeded with
// `trovato generate --users 20 --items 50 --comments 40 --tags 16`:
//
//   node b674-screenshots.mjs
//
// Chromium with a virtual authenticator (the DevTools WebAuthn domain) for
// each browser. It registers a passkey with the password, with an app code
// and with an existing passkey, signs in with each new one in a browser that
// holds only that one, and sets an app up on an account without a password.
// Needs ADMIN_A11Y_BASE (default http://localhost:3199), ADMIN_A11Y_PASSWORD
// for the generated members, DATABASE_URL for the site and
// B674_DISPOSABLE_DATABASE naming the same database (psql takes the
// password off two of them), and B674_REDIS_DB, the Redis database of the
// site's sessions, which `age-session.pl` beside this file patches to make one
// sign in an hour old. Writes the screenshots to OUT.
import { chromium } from 'playwright';
import { execFileSync } from 'node:child_process';
import { createHmac } from 'node:crypto';
import { mkdirSync } from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const HERE = path.dirname(fileURLToPath(import.meta.url));
const BASE = process.env.ADMIN_A11Y_BASE || 'http://localhost:3199';
const PASSWORD = process.env.ADMIN_A11Y_PASSWORD || 'ScreenshotAdmin123';
const DATABASE_URL = process.env.DATABASE_URL;
const REDIS_DB = process.env.B674_REDIS_DB || '7';
const OUT = process.env.B674_OUT || path.join(HERE, '../../docs/screenshots/B674');
const DESKTOP = { width: 1280, height: 900 };
const PHONE = { width: 390, height: 844 };

mkdirSync(OUT, { recursive: true });

function psql(sql, vars = {}) {
  const args = [DATABASE_URL, '-X', '-q', '-At', '-v', 'ON_ERROR_STOP=1'];
  for (const [name, value] of Object.entries(vars)) args.push('-v', `${name}=${value}`);
  return execFileSync('psql', args, { input: sql, encoding: 'utf8' }).trim();
}

function dropPassword(user) {
  psql(`UPDATE users SET pass = '' WHERE name = :'user'`, { user });
}

// RFC 6238, SHA-1, 6 digits, 30 s: what an authenticator app shows `steps`
// from now for the base32 key the setup page prints.
function totp(key, steps = 0) {
  const alphabet = 'ABCDEFGHIJKLMNOPQRSTUVWXYZ234567';
  let bits = '';
  for (const c of key.replace(/[\s=]/g, '').toUpperCase()) {
    bits += alphabet.indexOf(c).toString(2).padStart(5, '0');
  }
  const bytes = [];
  for (let i = 0; i + 8 <= bits.length; i += 8) bytes.push(parseInt(bits.slice(i, i + 8), 2));
  const counter = Math.floor(Date.now() / 1000 / 30) + steps;
  const msg = Buffer.alloc(8);
  msg.writeBigUInt64BE(BigInt(counter));
  const mac = createHmac('sha1', Buffer.from(bytes)).update(msg).digest();
  const offset = mac[mac.length - 1] & 0xf;
  const value = (mac.readUInt32BE(offset) & 0x7fffffff) % 1000000;
  return String(value).padStart(6, '0');
}

// A browser of its own, with a virtual authenticator holding `credentials`.
async function browserWith(browser, credentials = []) {
  const context = await browser.newContext({ viewport: DESKTOP });
  const page = await context.newPage();
  const cdp = await context.newCDPSession(page);
  await cdp.send('WebAuthn.enable');
  const { authenticatorId } = await cdp.send('WebAuthn.addVirtualAuthenticator', {
    options: {
      protocol: 'ctap2',
      transport: 'internal',
      hasResidentKey: true,
      hasUserVerification: true,
      isUserVerified: true,
      automaticPresenceSimulation: true,
    },
  });
  for (const credential of credentials) {
    await cdp.send('WebAuthn.addCredential', { authenticatorId, credential });
  }
  const held = async () => (await cdp.send('WebAuthn.getCredentials', { authenticatorId })).credentials;
  // Take back a credential another browser used, with its counter: a copy
  // left behind would show the server a counter that went back, which it
  // refuses as a cloned authenticator.
  const replace = async (credential) => {
    await cdp.send('WebAuthn.removeCredential', { authenticatorId, credentialId: credential.credentialId });
    await cdp.send('WebAuthn.addCredential', { authenticatorId, credential });
  };
  const remove = async (credentialId) =>
    cdp.send('WebAuthn.removeCredential', { authenticatorId, credentialId });
  const add = async (credential) => cdp.send('WebAuthn.addCredential', { authenticatorId, credential });
  return { context, page, held, replace, remove, add };
}

async function login(page, username) {
  await page.goto(`${BASE}/user/login`);
  await page.fill('#username', username);
  await page.fill('#password', PASSWORD);
  await Promise.all([
    page.waitForURL((u) => !u.pathname.startsWith('/user/login')),
    page.click('form#user_login [type=submit], form [type=submit]'),
  ]);
}

async function shoot(page, name) {
  await page.setViewportSize(DESKTOP);
  await page.screenshot({ path: path.join(OUT, `${name}-desktop.png`), fullPage: true });
  await page.setViewportSize(PHONE);
  await page.screenshot({ path: path.join(OUT, `${name}-phone.png`), fullPage: true });
  await page.setViewportSize(DESKTOP);
  console.log(`shot ${name}`);
}

// Press "Register a passkey" on the passkeys page as it is, and wait for it to
// reload with one more.
async function register(page, name) {
  const before = await page.locator('tr[data-credential-id]').count();
  if (name) await page.fill('#new-passkey-name', name);
  try {
    await Promise.all([
      page.waitForEvent('load', { timeout: 20000 }),
      page.click('#register-passkey'),
    ]);
  } catch (e) {
    const said = await page.evaluate(() => [
      document.getElementById('passkey-proof-error').textContent,
      document.getElementById('passkey-message').textContent,
    ]);
    throw new Error(`registration did not finish: ${JSON.stringify(said)}`);
  }
  await page.waitForLoadState('networkidle');
  const after = await page.locator('tr[data-credential-id]').count();
  if (after !== before + 1) throw new Error(`no new passkey: ${before} then ${after}`);
  console.log(`registered ${name || 'a passkey'} (${after} now)`);
}

// Sign in with the passkey `credential` alone, in a fresh browser.
async function signInWith(browser, username, credential) {
  const { context, page, held } = await browserWith(browser, [credential]);
  await page.goto(`${BASE}/user/login`);
  await page.fill('#username', username);
  await Promise.all([
    page.waitForURL((u) => !u.pathname.startsWith('/user/login')),
    page.click('#passkey-login-button'),
  ]);
  const profile = await page.goto(`${BASE}/user/profile`);
  if (profile.status() !== 200) throw new Error(`${username} not signed in by passkey`);
  console.log(`signed in as ${username} with passkey ${credential.credentialId.slice(0, 8)}`);
  const [used] = await held();
  await context.close();
  return used;
}

function newest(credentials, before) {
  const known = new Set(before.map((c) => c.credentialId));
  const fresh = credentials.filter((c) => !known.has(c.credentialId));
  if (fresh.length !== 1) throw new Error(`expected one new credential, got ${fresh.length}`);
  return fresh[0];
}

async function setUpApp(page, password) {
  await page.goto(`${BASE}/user/two-factor`);
  if (password) await page.fill('input[name=current_password]', password);
  await Promise.all([page.waitForEvent('load'), page.click('form#user_two_factor_setup [type=submit], #user-two-factor-setup [type=submit], form[action$="/setup"] [type=submit]')]);
  const key = (await page.textContent('#two-factor-key')).trim();
  await page.fill('form[action$="/confirm"] input[name=code]', totp(key));
  await Promise.all([page.waitForEvent('load'), page.click('form[action$="/confirm"] [type=submit]')]);
  if ((await page.locator('#two-factor-codes li').count()) !== 10) throw new Error('no recovery codes');
  console.log('app set up');
  return key;
}

// The five accounts as the generator left them, so the walk through can run
// again: a password, no factor, no passkey.
function reset() {
  psql(
    `WITH admin AS (SELECT pass FROM users WHERE name = 'gen_admin'),
          five AS (SELECT id FROM users WHERE name IN
            ('gen_user_1', 'gen_user_2', 'gen_user_3', 'gen_user_4', 'gen_user_5')),
          a AS (DELETE FROM webauthn_credentials WHERE user_id IN (SELECT id FROM five)),
          b AS (DELETE FROM user_recovery_codes WHERE user_id IN (SELECT id FROM five)),
          c AS (DELETE FROM user_totp WHERE user_id IN (SELECT id FROM five))
     UPDATE users SET pass = (SELECT pass FROM admin) WHERE id IN (SELECT id FROM five)`,
  );
}

// Register with an existing passkey as the proof, the new one made on
// "another device": once the existing one has answered the proof (the page
// then asks for the challenge), it leaves the authenticator, which would
// otherwise refuse to make a second passkey for the same account, and comes
// back with its counter after.
async function registerByPasskey(b, name) {
  let saved = [];
  await b.page.route('**/user/webauthn/register/start', async (route) => {
    saved = await b.held();
    for (const c of saved) await b.remove(c.credentialId);
    await route.continue();
  });
  try {
    await register(b.page, name);
  } finally {
    await b.page.unroute('**/user/webauthn/register/start');
  }
  const made = await b.held();
  for (const c of saved) await b.add(c);
  if (made.length !== 1) throw new Error(`expected the new passkey alone, got ${made.length}`);
  return made[0];
}

// `reset` deletes the five accounts' factors and replaces their passwords: it
// runs only on the database named in B674_DISPOSABLE_DATABASE, which must be
// the one DATABASE_URL opens, a site made for these screenshots.
function refuseAnyOtherDatabase() {
  const meant = process.env.B674_DISPOSABLE_DATABASE;
  const opened = psql('SELECT current_database()');
  if (!meant || meant !== opened) {
    throw new Error(
      `DATABASE_URL opens ${opened}; set B674_DISPOSABLE_DATABASE=${opened} only if it is a site made for these screenshots`,
    );
  }
}

async function main() {
  refuseAnyOtherDatabase();
  reset();
  const browser = await chromium.launch();
  try {
    // 1. A password: the page asks for it; a wrong one is refused at the field.
    {
      const b = await browserWith(browser);
      const { context, page, held, replace } = b;
      await login(page, 'gen_user_1');
      await page.goto(`${BASE}/user/passkeys`);
      await shoot(page, 'passkeys-password');
      await page.fill('#new-passkey-name', 'Work laptop');
      await page.fill('#passkey-proof-password', 'not the password');
      await page.click('#register-passkey');
      await page.locator('#passkey-proof-error').waitFor({ state: 'visible' });
      const kept = await page.inputValue('#new-passkey-name');
      const cleared = await page.inputValue('#passkey-proof-password');
      const focused = await page.evaluate(() => document.activeElement && document.activeElement.id);
      const invalid = await page.getAttribute('#passkey-proof-password', 'aria-invalid');
      console.log(`refused: name kept "${kept}", password "${cleared}", focus ${focused}, aria-invalid ${invalid}`);
      if (kept !== 'Work laptop' || cleared !== '' || focused !== 'passkey-proof-password') {
        throw new Error('the refusal is not at the field');
      }
      await shoot(page, 'passkeys-refused-password');
      await page.fill('#passkey-proof-password', PASSWORD);
      await register(page, '');
      const first = (await held())[0];
      await replace(await signInWith(browser, 'gen_user_1', first));
      // A password and a passkey: either way, shown both.
      await page.goto(`${BASE}/user/passkeys`);
      await shoot(page, 'passkeys-password-or-passkey');
      const made = await registerByPasskey(b, 'By passkey');
      await signInWith(browser, 'gen_user_1', made);
      await context.close();
    }

    // 2. An app: the code, not the password.
    {
      const { context, page, held } = await browserWith(browser);
      await login(page, 'gen_user_2');
      const key = await setUpApp(page, PASSWORD);
      await page.goto(`${BASE}/user/passkeys`);
      await shoot(page, 'passkeys-app');
      await page.fill('#passkey-proof-code', totp(key, 1));
      await register(page, 'Phone');
      await signInWith(browser, 'gen_user_2', (await held())[0]);
      await context.close();
    }

    // 3. Only a passkey: the device asks for it first.
    {
      const b = await browserWith(browser);
      const { context, page } = b;
      await login(page, 'gen_user_3');
      await page.goto(`${BASE}/user/passkeys`);
      await page.fill('#passkey-proof-password', PASSWORD);
      await register(page, 'First');
      dropPassword('gen_user_3');
      await page.goto(`${BASE}/user/passkeys`);
      await shoot(page, 'passkeys-only-passkey');
      const made = await registerByPasskey(b, 'Second');
      await signInWith(browser, 'gen_user_3', made);
      await context.close();
    }

    // 4. Nothing else, and a sign in an hour old: what to do, before the click.
    {
      const { context, page } = await browserWith(browser);
      await login(page, 'gen_user_4');
      dropPassword('gen_user_4');
      const id = (await context.cookies()).find((c) => c.name === 'id').value;
      execFileSync('perl', [path.join(HERE, 'scripts/b674-age-session.pl'), id, REDIS_DB, '3600']);
      await page.goto(`${BASE}/user/passkeys`);
      if (!(await page.isDisabled('#register-passkey'))) throw new Error('the button is not disabled');
      await shoot(page, 'passkeys-sign-in-too-old');
      await context.close();
    }

    // 5. No password: an app, after a recent sign in.
    {
      const { context, page } = await browserWith(browser);
      await login(page, 'gen_user_5');
      dropPassword('gen_user_5');
      await page.goto(`${BASE}/user/two-factor`);
      await shoot(page, 'two-factor-no-password');
      // The page that follows shows the account's recovery codes: not shot.
      await setUpApp(page, null);
      await context.close();
    }
  } finally {
    await browser.close();
  }
}

main().catch((e) => {
  console.error(e);
  process.exit(1);
});
