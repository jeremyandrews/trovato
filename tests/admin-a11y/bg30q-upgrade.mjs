// BG30q: a browser that visited the site before an upgrade gets the new
// stylesheets on its next page load, though the kernel's version number is
// the same (docs/design/themes.md, "Asset versioning"). Not part of `npm
// test`: it starts and restarts the server itself. Run by hand against a
// database seeded with scripts/seed-site.sh, with the server's own
// environment (DATABASE_URL, REDIS_URL, SITE_URL, COOKIE_SECURE=never):
//
//   PORT=3199 TROVATO=../../target/debug/trovato node bg30q-upgrade.mjs
//
// For WebKit and for Chromium at 390 wide, with one browser profile (its
// HTTP cache on disk) throughout: serve a copy of `static/` whose `base.css`
// lacks the sticky bar's rules, visit the holiday house, put the current
// `base.css` in place, restart the server, load the page again, scroll, and
// the bar must be fixed at the top of the window. Any failure fails the run.
//
// BG30Q_SHOTS=<dir> also writes a screenshot of each visit, scrolled.
import { chromium, webkit } from 'playwright';
import { spawn } from 'node:child_process';
import { fileURLToPath } from 'node:url';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';

const ROOT = fileURLToPath(new URL('../../', import.meta.url));
const TROVATO = path.resolve(process.env.TROVATO || `${ROOT}target/debug/trovato`);
const PORT = process.env.PORT || '3199';
const BASE = `http://localhost:${PORT}`;
const SHOTS = process.env.BG30Q_SHOTS;
const scratch = fs.mkdtempSync(path.join(os.tmpdir(), 'bg30q-'));
const STATIC = path.join(scratch, 'static');

/** `css` with no rule that matches the sticky bar, as before it had one. */
function withoutTheBar(css) {
  if (!css.includes('.sticky-bar {')) throw new Error('base.css does not style the sticky bar');
  return css.replaceAll('.sticky-bar', '.not-the-bar');
}

async function answers() {
  try {
    return (await fetch(`${BASE}/health`)).ok;
  } catch {
    return false;
  }
}

async function start() {
  if (await answers()) throw new Error(`something already serves ${BASE}`);
  const server = spawn(TROVATO, ['serve'], {
    cwd: ROOT,
    env: { ...process.env, PORT, STATIC_DIR: STATIC },
    stdio: 'ignore',
  });
  for (let i = 0; i < 240; i += 1) {
    if (server.exitCode !== null) throw new Error(`the server stopped with ${server.exitCode}`);
    if (await answers()) return server;
    await new Promise((resolve) => setTimeout(resolve, 250));
  }
  server.kill('SIGKILL');
  throw new Error('the server did not start');
}

async function stop(server) {
  if (server.exitCode !== null) return;
  const gone = new Promise((resolve) => server.once('exit', resolve));
  server.kill('SIGTERM');
  const hard = setTimeout(() => server.kill('SIGKILL'), 20_000);
  await gone;
  clearTimeout(hard);
}

/** Load the house, scroll until its header is gone, and read the bar. */
async function visit(context, shot) {
  const page = await context.newPage();
  await page.goto(`${BASE}/gather/b547_house`, { waitUntil: 'networkidle' });
  await page.evaluate(() => window.scrollTo(0, 1600));
  await page.waitForFunction(() => !document.querySelector('[data-sticky-bar]').hidden);
  await page.waitForTimeout(300);
  const seen = await page.evaluate(() => {
    const bar = document.querySelector('[data-sticky-bar]');
    const box = bar.getBoundingClientRect();
    return {
      sheet: document.querySelector('link[href^="/static/css/base.css"]').getAttribute('href'),
      position: getComputedStyle(bar).position,
      top: Math.round(box.top),
      onScreen: box.height > 0 && box.bottom > 0 && box.top < window.innerHeight,
    };
  });
  if (SHOTS) {
    fs.mkdirSync(SHOTS, { recursive: true });
    await page.screenshot({ path: path.join(SHOTS, shot) });
  }
  await page.close();
  return seen;
}

/** Set the site's sticky bar on or off through the customise screen, and
 * return how it was. */
async function setBar(on) {
  const browser = await chromium.launch();
  const page = await browser.newPage();
  await page.goto(`${BASE}/user/login`);
  await page.fill('#username', process.env.ADMIN_A11Y_USER || 'gen_admin');
  await page.fill('#password', process.env.ADMIN_A11Y_PASSWORD || 'b199-local-admin-pass');
  await Promise.all([page.waitForURL((u) => !u.pathname.startsWith('/user/login')), page.click('form [type=submit]')]);
  await page.goto(`${BASE}/admin/appearance/customise?theme=stock`);
  const was = await page.locator('#customise-sticky-bar').isChecked();
  await page.locator('#customise-sticky-bar').setChecked(on);
  await Promise.all([
    page.waitForURL(/said=saved/),
    page.locator('button[name="op"][value^="save"]').first().click(),
  ]);
  await browser.close();
  return was;
}

const failures = [];
let server;
let barWas;
try {
  fs.cpSync(path.join(ROOT, 'static'), STATIC, {
    recursive: true,
    filter: (from) => path.basename(from) !== 'pagefind',
  });
  const sheet = path.join(STATIC, 'css/base.css');
  const current = fs.readFileSync(sheet, 'utf8');
  for (const [name, engine] of [['webkit', webkit], ['chromium', chromium]]) {
    fs.writeFileSync(sheet, withoutTheBar(current));
    server = await start();
    barWas ??= await setBar(true);
    const context = await engine.launchPersistentContext(path.join(scratch, name), {
      viewport: { width: 390, height: 844 },
    });
    const before = await visit(context, `${name}-1-before-the-upgrade.png`);
    await stop(server);
    fs.writeFileSync(sheet, current);
    server = await start();
    const after = await visit(context, `${name}-2-after-the-upgrade.png`);
    await context.close();
    await stop(server);
    console.log(`${name} before the upgrade: ${JSON.stringify(before)}`);
    console.log(`${name} after the upgrade:  ${JSON.stringify(after)}`);
    // The first visit must miss the bar, or the second proves nothing.
    if (before.onScreen) failures.push(`${name}: the older stylesheet already shows the bar`);
    if (!after.onScreen || after.position !== 'fixed') {
      failures.push(`${name}: after the upgrade the bar is not on screen`);
    }
  }
} finally {
  if (server) await stop(server);
  // The site as it was, whether the check passed or failed.
  if (barWas === false) {
    server = await start();
    try {
      await setBar(false);
    } finally {
      await stop(server);
    }
  }
  fs.rmSync(scratch, { recursive: true, force: true });
}
for (const failure of failures) console.error(`FAILED ${failure}`);
console.log(failures.length ? `${failures.length} failed` : 'passed');
process.exit(failures.length ? 1 : 0);
