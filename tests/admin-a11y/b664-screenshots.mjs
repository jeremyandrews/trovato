// Screenshots for B664: the Feed section of the gather form, with the full
// text box ticked (the default) and unticked, at desktop and phone width, and
// the whole form once. Against a running kernel with the blog plugin on and a
// few real posts, signed in as an administrator. Unticks the box, saves,
// reopens the form to show the choice kept, and ticks it again. Not part of
// `npm test`; run by hand:
//
//   B664_BASE=http://localhost:3100 B664_USER=admin B664_PASSWORD=… node b664-screenshots.mjs
//
// Screenshots go to docs/images/admin-ux/b664/, or B664_OUT.
import { mkdirSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import AxeBuilder from '@axe-core/playwright';

const BASE = process.env.B664_BASE || 'http://localhost:3100';
const USER = process.env.B664_USER || 'admin';
const PASSWORD = process.env.B664_PASSWORD || '';
const OUT = process.env.B664_OUT || fileURLToPath(new URL('../../docs/images/admin-ux/b664/', import.meta.url));
const TAGS = ['wcag2a', 'wcag2aa', 'wcag21a', 'wcag21aa', 'wcag22aa'];
const SIZES = { desktop: { width: 1280, height: 900 }, phone: { width: 390, height: 844 } };
const EDIT = `${BASE}/admin/gather/blog_listing/edit`;

async function signIn(page) {
  await page.goto(`${BASE}/user/login`);
  const status = await page.evaluate(
    async ([username, password]) =>
      (
        await fetch('/user/login/json', {
          method: 'POST',
          headers: { 'content-type': 'application/json' },
          body: JSON.stringify({ username, password }),
        })
      ).status,
    [USER, PASSWORD],
  );
  if (status !== 200) throw new Error(`${USER} could not sign in: ${status}`);
}

async function axe(page, name) {
  const results = await new AxeBuilder({ page }).withTags(TAGS).include('#feed-settings').analyze();
  const bad = results.violations.map((v) => `${v.id} (${v.nodes.map((n) => n.target.join(' ')).join(', ')})`);
  console.log(`${name}: axe on the Feed section ${bad.length ? bad.join('; ') : 'clean'}`);
  if (bad.length) process.exitCode = 1;
}

async function feedShot(page, name) {
  const section = page.locator('#feed-settings');
  await section.scrollIntoViewIfNeeded();
  await axe(page, name);
  await section.screenshot({ path: `${OUT}${name}.png` });
}

async function ticked(page) {
  return page.locator('#feed_full_content').isChecked();
}

async function save(page) {
  await Promise.all([page.waitForNavigation(), page.locator('button#op').click()]);
}

async function feedCarriesContent(page) {
  return page.evaluate(async () => (await (await fetch('/blog/feed.xml')).text()).includes('<content:encoded>'));
}

mkdirSync(OUT, { recursive: true });
const browser = await chromium.launch();
try {
  for (const [size, viewport] of Object.entries(SIZES)) {
    const context = await browser.newContext({ viewport });
    const page = await context.newPage();
    await signIn(page);
    await page.goto(EDIT);
    if (!(await ticked(page))) throw new Error('the box should be ticked: the blog feed carries the full text');
    if (size === 'desktop') {
      await page.screenshot({ path: `${OUT}00-gather-form-full-desktop.png`, fullPage: true });
    }
    await feedShot(page, `01-feed-ticked-${size}`);

    // Whatever happens from here on, the box is ticked again before the
    // context closes: a failed run must not leave the blog feed on summary.
    try {
      await page.locator('#feed_full_content').uncheck();
      await feedShot(page, `02-feed-unticked-${size}`);
      await save(page);
      await page.goto(EDIT);
      if (await ticked(page)) throw new Error('unticked, saved and reopened, the box must stay unticked');
      await feedShot(page, `03-feed-unticked-reopened-${size}`);
      console.log(`${size}: saved unticked; the feed carries content: ${await feedCarriesContent(page)}`);
    } finally {
      await page.goto(EDIT);
      if (!(await ticked(page))) {
        await page.locator('#feed_full_content').check();
        await save(page);
        await page.goto(EDIT);
      }
    }
    if (!(await ticked(page))) throw new Error('ticked and saved, the box must be ticked again');
    console.log(`${size}: saved ticked; the feed carries content: ${await feedCarriesContent(page)}`);
    await context.close();
  }
} finally {
  await browser.close();
}
