// Screenshots for B657: the edit bar on public item pages. Against two running
// kernels: the theme demo (tests/theme-a11y/scripts/seed-site.sh) with the
// sailing site on the stock theme, the kernel site on trovato_rs and the venue
// on locanda, each read by its owner; and the admin accessibility site
// (scripts/seed-site.sh), whose "Spring campaign" stage gives the banner.
// Follows every link of each bar, as the person it was drawn for, and runs axe
// on every page shown. Not part of `npm test`; run by hand:
//
//   B657_PASSWORD=… node b657-screenshots.mjs
//
// Needs B657_THEMES (default port 3658), B657_ADMIN (default
// http://localhost:3657) and B657_PASSWORD, the password both sites were
// seeded with. Screenshots go to docs/images/admin-ux/b657/, or B657_OUT.
import { mkdirSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import AxeBuilder from '@axe-core/playwright';

const PORT = process.env.B657_THEMES || '3658';
const ADMIN = process.env.B657_ADMIN || 'http://localhost:3657';
const PASSWORD = process.env.B657_PASSWORD || '';
const OUT = process.env.B657_OUT || fileURLToPath(new URL('../../docs/images/admin-ux/b657/', import.meta.url));
const TAGS = ['wcag2a', 'wcag2aa', 'wcag21a', 'wcag21aa', 'wcag22aa'];
const DESKTOP = { width: 1280, height: 800 };
const PHONE = { width: 390, height: 844 };

const site = (name) => `http://${name}.demo.test:${PORT}`;

async function signIn(page, base, user) {
  await page.goto(`${base}/user/login`);
  const status = await page.evaluate(
    async ([username, password]) =>
      (
        await fetch('/user/login/json', {
          method: 'POST',
          headers: { 'content-type': 'application/json' },
          body: JSON.stringify({ username, password }),
        })
      ).status,
    [user, PASSWORD],
  );
  if (status !== 200) throw new Error(`${user} could not sign in at ${base}: ${status}`);
}

async function check(page, name) {
  const results = await new AxeBuilder({ page }).withTags(TAGS).analyze();
  const bad = results.violations.map((v) => `${v.id} (${v.nodes.map((n) => n.target.join(' ')).join(', ')})`);
  const wide = await page.evaluate(() => document.documentElement.scrollWidth - document.documentElement.clientWidth);
  // Asked from inside the page: only the browser resolves *.demo.test.
  const answers = await page
    .locator('nav.item-tasks a')
    .evaluateAll((all) => Promise.all(all.map(async (a) => (await fetch(a.href)).status)));
  console.log(`${name}: axe ${bad.length ? bad.join('; ') : 'clean'}; sideways ${wide}px; links ${answers.join(' ') || 'none'}`);
  if (bad.length || wide > 0 || answers.some((s) => s !== 200)) process.exitCode = 1;
}

async function shot(page, name, options = {}) {
  await page.waitForLoadState('networkidle');
  await check(page, name);
  await page.screenshot({ path: `${OUT}${name}.png`, ...options });
}

/** The page at `path` of `base`, at desktop and phone width. */
async function both(page, address, name) {
  for (const [width, viewport] of [['desktop', DESKTOP], ['phone', PHONE]]) {
    await page.setViewportSize(viewport);
    await page.goto(address);
    await shot(page, `${name}-${width}`);
  }
  await page.setViewportSize(DESKTOP);
}

async function main() {
  if (!PASSWORD) throw new Error('set B657_PASSWORD');
  mkdirSync(OUT, { recursive: true });
  const browser = await chromium.launch({ args: ['--host-resolver-rules=MAP *.demo.test 127.0.0.1'] });
  const visitor = async () => (await browser.newContext({ viewport: DESKTOP })).newPage();

  const SAILING = '/item/1722c12e-8399-9fa9-0639-1ce8d7b3f058';
  const KERNEL = '/item/6fdeaad4-4652-1a15-5b61-c4471638f889';
  const VENUE = '/item/e66d8dbb-ca53-70e3-2070-7f0e7243c067';
  if (process.env.B657_ONLY) {
    // One site, one owner, one name: for looking at the other themes.
    const [name, user, path, label] = process.env.B657_ONLY.split(',');
    const page = await visitor();
    await signIn(page, site(name), user);
    await both(page, `${site(name)}${path}`, label);
    await browser.close();
    return;
  }

  const elena = await visitor();
  await signIn(elena, site('sailing'), 'elena');
  await both(elena, `${site('sailing')}${SAILING}`, '01-stock');
  await elena.goto(`${site('sailing')}${SAILING}`);
  await shot(elena, '05-stock-full-page', { fullPage: true });
  await elena.locator('.scheme-choice input[value=dark]').check();
  await elena.evaluate(() => window.scrollTo(0, 0));
  await shot(elena, '04-stock-dark');
  await both(await visitor(), `${site('sailing')}${SAILING}`, '07-stock-signed-out');

  const karin = await visitor();
  await signIn(karin, site('kernel'), 'karin');
  await both(karin, `${site('kernel')}${KERNEL}`, '02-trovato-rs');

  const chiara = await visitor();
  await signIn(chiara, site('venue'), 'chiara');
  await both(chiara, `${site('venue')}${VENUE}`, '03-locanda');

  const admin = await visitor();
  await signIn(admin, ADMIN, 'gen_admin');
  await admin.goto(`${ADMIN}/admin/content?q=Opening+hours`);
  const id = (await admin.locator('tbody th a', { hasText: 'Opening hours' }).first().getAttribute('href')).match(/[0-9a-f-]{36}/)[0];
  await admin.goto(`${ADMIN}/admin`);
  await admin.selectOption('#stage_switch_form select[name=stage_id]', { label: 'Spring campaign' });
  await Promise.all([
    admin.waitForLoadState('load'),
    admin.locator('#stage_switch_form').getByRole('button', { name: 'Switch' }).click(),
  ]);
  await both(admin, `${ADMIN}/item/${id}`, '06-stage-banner');

  await browser.close();
}

await main();
