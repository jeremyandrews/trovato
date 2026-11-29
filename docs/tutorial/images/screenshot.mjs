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
// it. Usage for one-off captures:
//
//   node screenshot.mjs login <user> <password>     sign in, save the session
//   node screenshot.mjs page <url> <output> [w] [h] the viewport only
//   node screenshot.mjs fullpage <url> <output> [w] the whole page
//   node screenshot.mjs clip <url> <output> <selector>
//
// Settings come from the environment: BASE (default http://localhost:3000) and
// STATE_DIR (default the system temporary directory), where each signed-in
// session is saved as trovato-pw-<user>.json.
//
// Every capture fails, rather than saving the wrong picture, when a sign-in does
// not succeed, a page answers with an error status, a clip selector matches
// nothing, or a shot's "expect" selector is missing or matches fewer elements
// than "min".

import { chromium } from 'playwright';
import { readFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';

const BASE = (process.env.BASE || 'http://localhost:3000').replace(/\/$/, '');
const STATE_DIR = process.env.STATE_DIR || tmpdir();
const WIDTH = 1280;
const HEIGHT = 800;

const statePath = (user) => join(STATE_DIR, `trovato-pw-${user}.json`);

// Sign in through the real form and prove it worked: the kernel answers a
// failed sign-in with the login form again, so the password field must be gone
// and a signed-in page must not bounce back to /user/login.
async function signIn(browser, user, pass) {
  const context = await browser.newContext({ viewport: { width: WIDTH, height: HEIGHT } });
  const page = await context.newPage();
  await page.goto(BASE + '/user/login', { waitUntil: 'networkidle' });
  await page.fill('input[name="username"]', user);
  await page.fill('input[name="password"]', pass);
  await Promise.all([
    page.waitForNavigation({ waitUntil: 'networkidle' }),
    page.click('form button[type="submit"]:not([formaction])'),
  ]);
  if (await page.$('form input[name="password"]')) {
    throw new Error(`sign-in as ${user} failed: the login form came back (${page.url()})`);
  }
  await page.goto(BASE + '/user/profile', { waitUntil: 'networkidle' });
  if (new URL(page.url()).pathname.startsWith('/user/login')) {
    throw new Error(`sign-in as ${user} failed: /user/profile redirected to the login page`);
  }
  await context.storageState({ path: statePath(user) });
  await context.close();
  console.log(`Signed in as ${user}`);
}

async function open(browser, user, width) {
  return browser.newContext({
    viewport: { width: width || WIDTH, height: HEIGHT },
    ...(user ? { storageState: statePath(user) } : {}),
  });
}

async function visit(page, url) {
  const response = await page.goto(BASE + url, { waitUntil: 'networkidle', timeout: 30000 });
  if (!response || response.status() >= 400) {
    throw new Error(`${url} answered ${response ? response.status() : 'nothing'}`);
  }
  await page.waitForTimeout(500);
}

// Steps a shot can run before the capture, in order.
async function runSteps(page, steps) {
  for (const step of steps || []) {
    if (step.goto) await visit(page, step.goto);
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
}

async function shots(browser, listFile, only) {
  const list = JSON.parse(readFileSync(listFile, 'utf8'));
  const wanted = list.shots.filter((s) => !only || s.out.includes(only));
  const users = new Set(wanted.map((s) => s.as).filter(Boolean));
  for (const user of users) {
    const pass = list.accounts[user];
    if (!pass) throw new Error(`no password for ${user} in ${listFile}`);
    await signIn(browser, user, pass);
  }
  for (const shot of wanted) {
    const context = await open(browser, shot.as, shot.width);
    const page = await context.newPage();
    try {
      await visit(page, shot.url);
      await runSteps(page, shot.steps);
      await capture(page, shot);
    } finally {
      await context.close();
    }
  }
}

async function run() {
  const [, , action, ...args] = process.argv;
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
