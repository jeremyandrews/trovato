#!/usr/bin/env node
// Screenshot capture for the Ritrovo tutorial.
//
// Every image under docs/tutorial/images/part-NN/ comes from the shot list,
// shots.json, beside this file, taken against a site built by following the
// tutorial (all parts, with the full import). To regenerate them:
//
//   cd docs/tutorial/images
//   npm init -y && npm install playwright && npx playwright install chromium
//   BASE=http://localhost:3000 node screenshot.mjs shots shots.json
//   BASE=http://localhost:3000 node screenshot.mjs shots shots.json part-04
//
// The optional last argument keeps only the shots whose output path contains
// it. A shot's "out" is relative to the shot list's folder. Usage for one-off captures:
//
//   node screenshot.mjs login <user> <password>     sign in, save the session
//   node screenshot.mjs page <url> <output> [w] [h] the viewport only
//   node screenshot.mjs fullpage <url> <output> [w] the whole page
//   node screenshot.mjs clip <url> <output> <selector>
//
// Settings come from the environment: BASE (default http://localhost:3000) and
// STATE_DIR (default the system temporary directory), where each signed-in
// session is saved as trovato-pw-<user>-<host>.json. The base URL can also be
// given as an argument, anywhere on the line, which wins over BASE:
//
//   node screenshot.mjs --base http://a.localhost:3000 page / a-front.png
//   node screenshot.mjs --base=http://b.localhost:3000 shots shots.json
//
// A shot in a shot list may name its own "base", so one list can capture
// several hosts (two blogs of one network, say); each host keeps its own
// signed-in sessions, as a browser does. With AXE=1 every capture is also
// checked with axe-core (`npm install --no-save @axe-core/playwright`), and
// a serious or critical violation fails it. A saved session that still
// reaches /user/profile is reused, so a run signs in only when it must (sign-in
// is rate limited).
//
// Every capture fails, rather than saving the wrong picture, when a sign-in does
// not succeed, a page answers with an error status (other than the one a shot
// names in "status"), a clip selector matches
// nothing, or a shot's "expect" selector is missing or matches fewer elements
// than "min".

import { chromium } from 'playwright';
import { existsSync, readFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join, resolve } from 'node:path';

// `--base <url>` or `--base=<url>`, taken out of the arguments the actions read.
function takeBase(argv) {
  const rest = [];
  let base;
  for (let i = 0; i < argv.length; i++) {
    if (argv[i] === '--base') base = argv[++i];
    else if (argv[i].startsWith('--base=')) base = argv[i].slice('--base='.length);
    else rest.push(argv[i]);
  }
  if (base !== undefined && !/^https?:\/\/[^/]+/.test(base)) {
    throw new Error(`--base wants a URL such as http://localhost:3000, not ${base}`);
  }
  return { base, rest };
}

const ARGS = takeBase(process.argv.slice(2));
const BASE = (ARGS.base || process.env.BASE || 'http://localhost:3000').replace(/\/$/, '');
const AXE = process.env.AXE === '1';
const STATE_DIR = process.env.STATE_DIR || tmpdir();
const WIDTH = 1280;
const HEIGHT = 800;

// One saved session per account and host: a session cookie belongs to the
// host that set it.
const statePath = (user, base = BASE) =>
  join(STATE_DIR, `trovato-pw-${user}-${new URL(base).host.replace(/[^a-z0-9.-]/gi, '_')}.json`);

// Sign in through the real form and prove it worked: the kernel answers a
// failed sign-in with the login form again, so the password field must be gone
// and a signed-in page must not bounce back to /user/login.
async function signIn(browser, user, pass, base = BASE) {
  const context = await browser.newContext({ viewport: { width: WIDTH, height: HEIGHT } });
  const page = await context.newPage();
  await page.goto(base + '/user/login', { waitUntil: 'networkidle' });
  await page.fill('input[name="username"]', user);
  await page.fill('input[name="password"]', pass);
  await Promise.all([
    page.waitForNavigation({ waitUntil: 'networkidle' }),
    page.click('form button[type="submit"]:not([formaction])'),
  ]);
  if (await page.$('form input[name="password"]')) {
    throw new Error(`sign-in as ${user} failed: the login form came back (${page.url()})`);
  }
  await page.goto(base + '/user/profile', { waitUntil: 'networkidle' });
  if (new URL(page.url()).pathname.startsWith('/user/login')) {
    throw new Error(`sign-in as ${user} failed: /user/profile redirected to the login page`);
  }
  await context.storageState({ path: statePath(user, base) });
  await context.close();
  console.log(`Signed in as ${user} on ${base}`);
}

async function open(browser, user, width, base = BASE) {
  return browser.newContext({
    viewport: { width: width || WIDTH, height: HEIGHT },
    ...(user ? { storageState: statePath(user, base) } : {}),
  });
}

// A saved session is good when /user/profile does not bounce to /user/login.
async function sessionValid(browser, user, base = BASE) {
  if (!existsSync(statePath(user, base))) return false;
  const context = await open(browser, user, undefined, base);
  try {
    const page = await context.newPage();
    await page.goto(base + '/user/profile', { waitUntil: 'networkidle' });
    return !new URL(page.url()).pathname.startsWith('/user/login');
  } finally {
    await context.close();
  }
}

// A shot's "status" names the one status it expects (e.g. 503 for the
// maintenance page); any other status, a success included, fails the capture.
async function visit(page, url, status, base = BASE) {
  const response = await page.goto(base + url, { waitUntil: 'networkidle', timeout: 30000 });
  const got = response ? response.status() : 'nothing';
  if (status) {
    // A shot naming a status pictures that answer and no other: a healthy
    // page in its place is the wrong picture.
    if (got !== status) throw new Error(`${url} answered ${got}, not the ${status} the shot names`);
  } else if (!response || got >= 400) {
    throw new Error(`${url} answered ${got}`);
  }
  await page.waitForTimeout(500);
}

// Steps a shot can run before the capture, in order.
// "others" collects the extra contexts an openAs step opens, so the caller can
// close them after the capture.
async function runSteps(page, steps, browser, others = [], base = BASE) {
  for (const step of steps || []) {
    if (step.goto) await visit(page, step.goto, undefined, base);
    // Open a page as another account and keep it open until the shot is taken,
    // e.g. {"openAs": "editor_alice", "url": "/item/<id>/edit"} so that the
    // shot's own account sees Alice's content lock.
    else if (step.openAs) {
      const other = await open(browser, step.openAs, undefined, base);
      others.push(other);
      await visit(await other.newPage(), step.url, undefined, base);
    }
    else if (step.fill) await page.fill(step.fill, step.value);
    else if (step.select) await page.selectOption(step.select, { label: step.label });
    else if (step.check) await page.check(step.check);
    else if (step.click) {
      if (step.navigates) {
        await Promise.all([page.waitForNavigation({ waitUntil: 'networkidle' }), page.click(step.click)]);
      } else {
        await page.click(step.click);
      }
    } else if (step.waitFor) await page.waitForSelector(step.waitFor, { timeout: 30000 });
    else if (step.wait) await page.waitForTimeout(step.wait);
    // Run a script in the page, e.g. "document.querySelector('form').noValidate = true"
    // to send a form past the browser's own required-field check.
    else if (step.eval) await page.evaluate(step.eval);
    else if (step.hover) await page.hover(step.hover);
    else throw new Error(`unknown step ${JSON.stringify(step)}`);
  }
  await page.waitForTimeout(300);
}

async function capture(page, shot) {
  if (shot.expect) {
    const count = await page.locator(shot.expect).count();
    if (count < (shot.min || 1)) {
      throw new Error(`${shot.out}: "${shot.expect}" matched ${count}, wanted at least ${shot.min || 1}`);
    }
  }
  if (shot.clip) {
    const el = await page.$(shot.clip);
    if (!el) throw new Error(`${shot.out}: clip selector "${shot.clip}" matched nothing`);
    await el.scrollIntoViewIfNeeded();
    await el.screenshot({ path: shot.out });
  } else {
    await page.screenshot({ path: shot.out, fullPage: shot.full !== false });
  }
  console.log(`Saved: ${shot.out}`);
  if (AXE) await axe(page, shot.out);
}

// axe-core on the captured page: every violation is listed, and a serious or
// critical one fails the capture.
async function axe(page, label) {
  const { default: AxeBuilder } = await import('@axe-core/playwright');
  const results = await new AxeBuilder({ page }).withTags(['wcag2a', 'wcag2aa', 'wcag21a', 'wcag21aa', 'wcag22aa']).analyze();
  const blocking = results.violations.filter((v) => v.impact === 'serious' || v.impact === 'critical');
  console.log(
    `axe ${label}: ${results.violations.length} violation(s), ${blocking.length} serious or critical` +
      results.violations.map((v) => `\n  ${v.impact} ${v.id}: ${v.nodes.length} node(s)`).join(''),
  );
  if (blocking.length) {
    throw new Error(`${label}: ${blocking.map((v) => v.id).join(', ')}`);
  }
}

async function shots(browser, listFile, only) {
  const list = JSON.parse(readFileSync(listFile, 'utf8'));
  const wanted = list.shots.filter((s) => !only || s.out.includes(only));
  const baseOf = (s) => (s.base || BASE).replace(/\/$/, '');
  // Each account signs in once on each host its shots visit.
  const logins = new Map();
  for (const s of wanted) {
    for (const user of [s.as, ...(s.steps || []).map((step) => step.openAs)].filter(Boolean)) {
      logins.set(`${user} ${baseOf(s)}`, [user, baseOf(s)]);
    }
  }
  for (const [user, base] of logins.values()) {
    const pass = list.accounts[user];
    if (!pass) throw new Error(`no password for ${user} in ${listFile}`);
    if (await sessionValid(browser, user, base)) console.log(`Reusing the saved session of ${user} on ${base}`);
    else await signIn(browser, user, pass, base);
  }
  for (const listed of wanted) {
    // "out" is relative to the shot list's folder, wherever the run starts.
    const shot = { ...listed, out: resolve(dirname(listFile), listed.out) };
    const base = baseOf(shot);
    const context = await open(browser, shot.as, shot.width, base);
    const page = await context.newPage();
    const others = [];
    try {
      await visit(page, shot.url, shot.status, base);
      await runSteps(page, shot.steps, browser, others, base);
      await capture(page, shot);
    } finally {
      await context.close();
      for (const other of others) await other.close();
    }
  }
}

async function run() {
  const [action, ...args] = ARGS.rest;
  const browser = await chromium.launch();
  try {
    switch (action) {
      case 'shots':
        await shots(browser, args[0] || 'shots.json', args[1]);
        break;
      case 'login':
        await signIn(browser, args[0] || 'admin', args[1] || '');
        break;
      case 'page':
      case 'fullpage':
      case 'clip': {
        const [url, out, third, fourth] = args;
        const user = process.env.AS;
        const width = action === 'clip' ? undefined : parseInt(third) || undefined;
        const context = await open(browser, user, width);
        const page = await context.newPage();
        if (action === 'page' && fourth) {
          await page.setViewportSize({ width: width || WIDTH, height: parseInt(fourth) });
        }
        await visit(page, url);
        await capture(page, {
          out,
          full: action === 'fullpage',
          clip: action === 'clip' ? third : undefined,
        });
        break;
      }
      default:
        console.error(`Unknown action: ${action}`);
        process.exitCode = 1;
    }
  } finally {
    await browser.close();
  }
}

run().catch((e) => {
  console.error(e.message || e);
  process.exit(1);
});
