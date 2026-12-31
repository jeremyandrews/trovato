// One-off walkthrough and capture for B676: a new install, its first
// administrator signing in, held on the page that sets up a second factor,
// setting up an authenticator app there and reaching the admin pages; then
// the add role form with the box ticked. Not part of `npm test`; run by hand
// against a server just started on an empty database, as INSTALL.md says:
//
//   B676_BASE=http://localhost:3676 node b676-screenshots.mjs
//
// With B676_PLAIN=1 it instead signs in on a server with no ENCRYPTION_KEY at
// an address where passkeys do not work (B676_BASE, which the browser maps to
// 127.0.0.1:B676_PORT) and captures the warning on the admin pages and the
// status report.
//
// It plays the authenticator app itself (RFC 6238, from the key the page
// shows). It never captures the QR code, the key or the recovery codes: those
// pages are left out of the screenshots, and the account is thrown away.
// Every click and every page it fills in is counted and printed.
import { chromium } from 'playwright';
import { createHmac } from 'node:crypto';
import fs from 'node:fs';

const BASE = process.env.B676_BASE || 'http://localhost:3676';
const PLAIN = process.env.B676_PLAIN === '1';
const USER = process.env.B676_USER || 'admin';
const PASSWORD = process.env.B676_PASSWORD || 'b676-walkthrough-password';
const OUT = '../../docs/screenshots/B676';
const WIDTHS = [1440, 390];

let clicks = 0;
let steps = 0;
const log = (what) => console.log(`step ${++steps} (${clicks} clicks so far): ${what}`);

async function click(page, selector) {
  clicks += 1;
  await Promise.all([page.waitForLoadState('load'), page.click(selector)]);
}

// The authenticator app: base32 key in groups, SHA-1, 30 s, 6 digits.
function totp(grouped) {
  const alphabet = 'ABCDEFGHIJKLMNOPQRSTUVWXYZ234567';
  let bits = '';
  for (const c of grouped.replace(/\s+/g, '').toUpperCase()) {
    bits += alphabet.indexOf(c).toString(2).padStart(5, '0');
  }
  const bytes = Buffer.from(bits.match(/.{8}/g).map((b) => parseInt(b, 2)));
  const counter = Buffer.alloc(8);
  counter.writeBigUInt64BE(BigInt(Math.floor(Date.now() / 1000 / 30)));
  const mac = createHmac('sha1', bytes).update(counter).digest();
  const offset = mac[mac.length - 1] & 0xf;
  const code = (mac.readUInt32BE(offset) & 0x7fffffff) % 1_000_000;
  return String(code).padStart(6, '0');
}

async function shoot(browser, cookies, path, name) {
  for (const width of WIDTHS) {
    const context = await browser.newContext({ viewport: { width, height: 900 } });
    await context.addCookies(cookies);
    const page = await context.newPage();
    await page.goto(`${BASE}${path}`);
    await page.screenshot({ path: `${OUT}/${name}-${width}.png`, fullPage: true });
    await context.close();
  }
}

async function signIn(page, destination) {
  await page.goto(`${BASE}/user/login?destination=${encodeURIComponent(destination)}`);
  await page.fill('#username', USER);
  await page.fill('#password', PASSWORD);
  await click(page, '#user_login [type=submit]');
}

fs.mkdirSync(OUT, { recursive: true });
const port = process.env.B676_PORT || '3677';
const host = new URL(BASE).hostname;
const browser = await chromium.launch(
  PLAIN ? { args: [`--host-resolver-rules=MAP ${host} 127.0.0.1:${port}`] } : {},
);
const context = await browser.newContext({ viewport: { width: 1440, height: 900 } });
const page = await context.newPage();

if (PLAIN) {
  await signIn(page, '/admin');
  log(`signed in, now at ${new URL(page.url()).pathname}`);
  const cookies = await context.cookies();
  await shoot(browser, cookies, '/admin', 'no-key-admin');
  await shoot(browser, cookies, '/admin/reports/status', 'no-key-status');
  await browser.close();
  process.exit(0);
}

// The web installer, as INSTALL.md step 6 says.
await page.goto(`${BASE}/`);
log(`opened the site, at ${new URL(page.url()).pathname}`);
await click(page, 'a[href="/install/admin"]');
log('welcome page: Continue');
await page.fill('#username', USER);
await page.fill('#email', 'admin@example.com');
await page.fill('#password', PASSWORD);
await page.fill('#password_confirm', PASSWORD);
await click(page, 'form [type=submit]');
log('administrator account form submitted');
await page.fill('#site_name', 'B676 Walkthrough');
await click(page, 'form [type=submit]');
log(`site form submitted, at ${new URL(page.url()).pathname}`);
const complete = await page.content();
if (!complete.includes('second factor')) throw new Error('the complete page does not say what comes next');
await click(page, 'a[href="/admin"]');
log(`Admin Dashboard, at ${new URL(page.url()).pathname}`);

// Sign in: held on the page that sets up a factor.
await page.fill('#username', USER);
await page.fill('#password', PASSWORD);
await click(page, '#user_login [type=submit]');
const held = new URL(page.url()).pathname;
log(`signed in, at ${held}`);
if (held !== '/user/two-factor') throw new Error(`not held: ${held}`);
await shoot(browser, await context.cookies(), '/user/two-factor', 'held-administrator');

// Set up the app.
await page.fill('#current_password', PASSWORD);
await click(page, '#user_two_factor_setup [type=submit]');
log('typed the password and asked to set up the app (the QR code and key are shown)');
const key = (await page.textContent('#two-factor-key')).trim();
await page.fill('#code', totp(key));
await click(page, '#user_two_factor_confirm [type=submit]');
log('scanned the code with the app and typed the six digits');
if (!(await page.isVisible('#two-factor-codes'))) throw new Error('no recovery codes');
await click(page, 'text=I have saved my recovery codes');
const reached = new URL(page.url()).pathname;
log(`saved the recovery codes and went on, at ${reached}`);
if (reached !== '/admin') throw new Error(`did not reach /admin: ${reached}`);

await shoot(browser, await context.cookies(), '/admin/people/roles/add', 'new-role-form');
console.log(`total: ${steps} steps, ${clicks} clicks`);
await browser.close();
