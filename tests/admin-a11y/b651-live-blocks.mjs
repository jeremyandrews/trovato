// B651: live blocks on a Landing page, as an owner places them and a visitor
// uses them. Not part of `npm test`; run by hand against a site seeded with
// `trovato generate` that runs `test_page_builder_components`:
//
//   ADMIN_A11Y_BASE=http://localhost:3651 node b651-live-blocks.mjs
//
// It does three things in a browser:
//
//   1. as gen_admin, with the mouse: open Add Landing page, drag a Live counter
//      and a Live signup form onto the canvas, set a field of each and save,
//      counting clicks, keystrokes and drags;
//   2. signed out: see the number, send the form with a mistake (the same page
//      under 422 with the error and the text), then send it right and see the
//      number go up by one;
//   3. both tasks by keyboard alone: as gen_admin placing the blocks, then
//      signed out sending the form wrong and right.
//
// It writes screenshots into docs/images/admin-ux/b651/ (1440 and 390 pixels,
// light and dark) and runs axe on the canvas and the page. It deletes the items
// it made; the signups and counters stay in the fixture plugin's own tables,
// which have no screen, so give it a database of its own and drop that. Any
// problem or violation fails the run.
import { chromium } from 'playwright';
import AxeBuilder from '@axe-core/playwright';
import { mkdirSync } from 'node:fs';
import { fileURLToPath } from 'node:url';

const BASE = process.env.ADMIN_A11Y_BASE || 'http://localhost:3651';
const PASSWORD = process.env.ADMIN_A11Y_PASSWORD || 'B651-walkthrough-only';
const ADMIN = process.env.ADMIN_A11Y_USER || 'gen_admin';
const OUT = fileURLToPath(new URL('../../docs/images/admin-ux/b651/', import.meta.url));
const STAMP = Date.now();
mkdirSync(OUT, { recursive: true });

/** Counts of what a person does: clicks, keystrokes, drags. */
class Tally {
  constructor() {
    this.clicks = 0;
    this.keys = 0;
    this.drags = 0;
  }
  async click(locator) {
    this.clicks += 1;
    await locator.click();
  }
  async type(locator, text) {
    this.clicks += 1;
    await locator.click();
    this.keys += text.length;
    await locator.pressSequentially(text);
  }
  async replace(page, locator, text) {
    this.clicks += 1;
    await locator.click();
    await this.press(page, 'ControlOrMeta+A');
    this.keys += text.length;
    await locator.pressSequentially(text);
  }
  async press(page, key) {
    this.keys += 1;
    await page.keyboard.press(key);
  }
  /** Pick `value` in a native select: one click opens it, one picks. */
  async select(locator, value) {
    this.clicks += 2;
    await locator.selectOption(value);
  }
  async drag(page, type) {
    this.drags += 1;
    const source = page.getByTestId(`drawer-item:${type}`);
    const canvas = canvasRoot(page);
    const zone = canvas.locator('[data-puck-dropzone]').first();
    await wheelTo(page, source);
    const placed = canvas.locator('[data-puck-component]');
    const count = await placed.count();
    const from = await source.boundingBox();
    await page.mouse.move(from.x + 30, from.y + 20);
    await page.mouse.down();
    await page.mouse.move(from.x + 70, from.y + 30, { steps: 5 });
    // Near an edge of the window the drag scrolls it, so aim again at the end:
    // at the middle of an empty canvas, or just under the last block.
    for (let n = 0; n < 4; n += 1) {
      const area = await zone.boundingBox();
      const last = count ? await placed.last().boundingBox() : null;
      const y = last ? last.y + last.height - 5 : area.y + area.height / 2;
      await page.mouse.move(area.x + area.width / 2 + n, y, { steps: 15 });
      await page.waitForTimeout(200);
    }
    await page.mouse.up();
    await placed.nth(count).waitFor();
    await page.locator(`[data-page-builder] [id^="${type}-"]`).first().waitFor();
  }
  toString() {
    return `${this.clicks} clicks, ${this.keys} keystrokes, ${this.drags} drags`;
  }
}

/** Turn the wheel over the component list until `entry` is in the window. */
async function wheelTo(page, entry) {
  const shown = () => entry.evaluate((el) => {
    const box = el.getBoundingClientRect();
    return box.bottom < innerHeight - 200 && el.contains(document.elementFromPoint(box.x + 20, box.y + 10));
  });
  const top = page.locator('[data-page-builder]');
  // Clear of the window's edges, where a drag scrolls the page.
  await top.evaluate((el) => window.scrollBy(0, el.getBoundingClientRect().y - 130));
  await page.waitForTimeout(200);
  const area = await top.boundingBox();
  await page.mouse.move(area.x + 100, area.y + 300);
  for (let n = 0; n < 40 && !(await shown()); n += 1) {
    await page.mouse.wheel(0, 60);
    await page.waitForTimeout(150);
  }
  await page.waitForTimeout(500);
}

const canvasRoot = (page) => page.frameLocator('#preview-frame');

const failures = [];
const problems = [];
const notes = [];
const made = [];
const counts = {};
const expect = (ok, what) => {
  if (!ok) problems.push(what);
};

async function newPage(browser, options = {}) {
  const context = await browser.newContext({ baseURL: BASE, viewport: { width: 1440, height: 900 }, ...options });
  context.setDefaultTimeout(8000);
  const page = await context.newPage();
  page.on('pageerror', (e) => problems.push(`page error: ${e.message}`));
  page.on('console', (m) => {
    // The editor library writes empty inline styles, which the policy drops.
    const known = m.text().includes('422') || m.text().startsWith('Applying inline style');
    if (m.type() === 'error' && !known) problems.push(`console: ${m.text()}`);
  });
  return page;
}

async function signIn(browser) {
  const page = await newPage(browser);
  await page.goto('/user/login');
  await page.locator('#username').fill(ADMIN);
  await page.locator('#password').fill(PASSWORD);
  await Promise.all([
    page.waitForURL((url) => !url.pathname.startsWith('/user/login')),
    page.click('form [type=submit]'),
  ]);
  return page;
}

/** `name` at both widths, light and dark; `before` runs at each width. */
async function shoot(page, name, before = async () => {}) {
  for (const width of [1440, 390]) {
    await page.setViewportSize({ width, height: 900 });
    for (const colorScheme of ['light', 'dark']) {
      await page.emulateMedia({ colorScheme });
      await before(page, width);
      await page.waitForTimeout(500);
      await page.screenshot({ path: `${OUT}${name}-${colorScheme}-${width}.png` });
    }
  }
  await page.emulateMedia({ colorScheme: 'light' });
  await page.setViewportSize({ width: 1440, height: 900 });
}

async function axe(page, screen) {
  for (const colorScheme of ['light', 'dark']) {
    await page.emulateMedia({ colorScheme });
    await page.waitForTimeout(300);
    const { violations } = await new AxeBuilder({ page })
      .withTags(['wcag2a', 'wcag2aa', 'wcag21a', 'wcag21aa', 'wcag22aa'])
      .analyze();
    for (const violation of violations) {
      for (const node of violation.nodes) {
        failures.push({ screen, colorScheme, id: violation.id, target: node.target.join(' ') });
      }
    }
    notes.push(`axe ${screen} (${colorScheme}): ${violations.length} violations`);
  }
  await page.emulateMedia({ colorScheme: 'light' });
}

const field = (page, name) => page.locator(`[data-page-builder] [name="${name}"]`).first();

async function save(page) {
  await Promise.all([
    page.waitForURL((url) => !url.pathname.includes('/add/')),
    page.getByRole('button', { name: 'Save', exact: true }).first().click(),
  ]);
}

/** The landing page with `title`, by its address after the save. */
async function savedItem(page) {
  const id = (new URL(page.url()).pathname.match(/[0-9a-f-]{36}/) ?? [])[0];
  if (id) return id;
  const href = await page.locator('link[rel=canonical], a[href*="/item/"]').first().getAttribute('href');
  return (href.match(/[0-9a-f-]{36}/) ?? [])[0];
}

/** Delete the items the walk made, as an administrator does. */
async function removeMade(browser) {
  if (!made.length) return;
  const page = await signIn(browser);
  for (const id of made) {
    await page.goto(`/item/${id}/delete`);
    await Promise.all([page.waitForNavigation(), page.locator('main form button[type=submit]').first().click()]);
    const gone = await page.request.get(`/item/${id}`);
    expect(gone.status() === 404, `item ${id} is still there (${gone.status()})`);
  }
}

const number = async (page) => Number(await page.locator('.live-counter__value').innerText());

const browser = await chromium.launch();
try {
  const page = await signIn(browser);
  const counter = `walk-${STAMP}`;

  // The component list, in a window of its own: a narrow one closes it.
  const listPage = await page.context().newPage();
  await listPage.goto('/item/add/landing_page');
  const entry = listPage.getByTestId('drawer-item:LiveSignup');
  await entry.waitFor();
  await shoot(listPage, 'block-list', async () => {
    await listPage.waitForTimeout(600);
    if (!(await entry.isVisible())) await listPage.locator('button[title="Toggle left sidebar"]').first().click();
    await entry.waitFor();
    await wheelTo(listPage, entry);
  });
  await listPage.close();

  // 1. Place both blocks with the mouse.
  const tally = new Tally();
  await page.goto('/admin');
  await tally.click(page.locator('a[href="/item/add/landing_page"]:visible').first());
  await page.getByTestId('drawer-item:LiveCounter').waitFor();
  await tally.type(page.locator('#title'), `Open evening ${STAMP}`);
  await tally.drag(page, 'LiveCounter');
  await tally.replace(page, field(page, 'label'), 'People coming');
  await tally.replace(page, field(page, 'counter'), counter);
  await tally.drag(page, 'LiveSignup');
  await tally.replace(page, field(page, 'heading'), 'Save me a place');
  await tally.replace(page, field(page, 'counter'), counter);
  const canvas = canvasRoot(page);
  await canvas.locator('.live-counter__label', { hasText: 'People coming' }).waitFor();
  await canvas.locator('.live-signup__heading', { hasText: 'Save me a place' }).waitFor();
  const controls = canvas.locator('.pb-live--live-signup').locator('input:not([type=hidden]), textarea, button');
  const enabled = await controls.evaluateAll((all) => all.filter((c) => !c.disabled).length);
  expect((await controls.count()) >= 3 && enabled === 0, `canvas form: ${await controls.count()} controls, ${enabled} enabled`);
  expect((await canvas.locator('[name=_token], [name=_form_build_id]').count()) === 0, 'the canvas form holds a token');
  await shoot(page, 'canvas', async (p) => p.locator('#preview-frame').scrollIntoViewIfNeeded());
  await axe(page, 'canvas');
  const published = page.locator('input[name=status][type=checkbox]');
  if ((await published.count()) && !(await published.isChecked())) await tally.click(published);
  tally.clicks += 1;
  await save(page);
  counts.mouse = tally.toString();
  const id = await savedItem(page);
  made.push(id);

  // 2. A visitor, signed out.
  const visitor = await newPage(browser);
  const first = await visitor.goto(`/item/${id}`);
  counts.cacheControl = first.headers()['cache-control'];
  expect(counts.cacheControl === 'private, no-store', `cache-control: ${counts.cacheControl}`);
  const before = await number(visitor);
  await shoot(visitor, 'published');
  await axe(visitor, 'published page');
  await visitor.getByLabel('Email address').fill('ada');
  await visitor.getByLabel('Anything to add').fill('Two of us');
  const [refused] = await Promise.all([
    visitor.waitForNavigation(),
    visitor.getByRole('button', { name: 'Sign up' }).click(),
  ]);
  expect(refused.status() === 422, `a mistake answers ${refused.status()}`);
  expect((await visitor.getByLabel('Email address').inputValue()) === 'ada', 'the typed address is gone');
  expect((await visitor.getByLabel('Anything to add').inputValue()) === 'Two of us', 'the typed note is gone');
  await visitor.getByText('Enter a full email address.').first().waitFor();
  expect((await number(visitor)) === before, 'the number moved on a refused form');
  await shoot(visitor, 'form-error');
  await axe(visitor, 'page with a form error');
  await visitor.getByLabel('Email address').fill('ada@example.org');
  await Promise.all([visitor.waitForNavigation(), visitor.getByRole('button', { name: 'Sign up' }).click()]);
  await visitor.getByText('You are signed up.').waitFor();
  expect((await number(visitor)) === before + 1, `the number is ${await number(visitor)}, not ${before + 1}`);
  const other = await newPage(browser);
  await other.goto(`/item/${id}`);
  counts.counter = { before, after: await number(other) };
  expect(counts.counter.after === before + 1, 'another visitor sees an old number');

  // 3. The first task by keyboard alone.
  const keys = new Tally();
  const tabTo = async (locator, what, on = page, tally = keys) => {
    for (let n = 0; n < 150; n += 1) {
      if ((await locator.count()) && (await locator.evaluate((el) => el === document.activeElement))) return true;
      await tally.press(on, 'Tab');
    }
    problems.push(`keyboard: Tab never reached ${what}`);
    return false;
  };
  const write = async (text, on = page, tally = keys) => {
    await tally.press(on, 'ControlOrMeta+A');
    await on.keyboard.type(text);
    tally.keys += text.length;
  };
  await page.goto('/item/add/landing_page');
  await page.getByTestId('drawer-item:LiveCounter').waitFor();
  await tabTo(page.locator('#title'), 'the title');
  await write(`Keyboard evening ${STAMP}`);
  for (const [type, name, text] of [
    ['LiveCounter', 'label', 'Placed by keyboard'],
    ['LiveSignup', 'heading', 'Typed by keyboard'],
  ]) {
    await tabTo(page.getByTestId(`drawer-item:${type}`), `the ${type} entry`);
    await keys.press(page, 'Enter');
    await page.locator(`[data-page-builder] [id^="${type}-"]`).first().waitFor({ timeout: 8000 });
    await tabTo(field(page, name), `the ${name} field`);
    await write(text);
    await canvasRoot(page).getByText(text).waitFor();
  }
  await tabTo(page.getByRole('button', { name: 'Save', exact: true }).first(), 'Save');
  await Promise.all([
    page.waitForURL((url) => !url.pathname.includes('/add/')),
    keys.press(page, 'Enter'),
  ]);
  counts.keyboard = keys.toString();
  const typed = await savedItem(page);
  made.push(typed);
  await other.goto(`/item/${typed}`);
  expect((await other.locator('.live-signup__heading').innerText()) === 'Typed by keyboard', 'the keyboard page is not published as typed');

  // The published form, signed out, by keyboard: wrong, then right.
  const sending = new Tally();
  const send = async (address) => {
    await tabTo(other.getByLabel('Email address'), 'the address', other, sending);
    await write(address, other, sending);
    await tabTo(other.getByRole('button', { name: 'Sign up' }), 'Sign up', other, sending);
    const [answer] = await Promise.all([other.waitForNavigation(), sending.press(other, 'Enter')]);
    return answer;
  };
  const start = await number(other);
  expect((await send('grace')).status() === 422, 'keyboard: a mistake is not answered 422');
  await other.getByText('Enter a full email address.').first().waitFor();
  expect((await other.getByLabel('Email address').inputValue()) === 'grace', 'keyboard: the typed address is gone');
  await send('grace@example.org');
  await other.getByText('You are signed up.').waitFor();
  expect((await number(other)) === start + 1, `keyboard: the number is ${await number(other)}, not ${start + 1}`);
  counts.keyboardForm = sending.toString();
} catch (error) {
  problems.push(String(error.stack ?? error));
} finally {
  await removeMade(browser).catch((error) => problems.push(`clean up: ${error.message}`));
  await browser.close();
}

console.log(JSON.stringify({ counts, notes, made }, null, 2));
if (problems.length) console.log(`Problems:\n${problems.join('\n')}`);
if (failures.length) console.log(`Violations:\n${JSON.stringify(failures, null, 2)}`);
if (problems.length || failures.length) process.exitCode = 1;
else console.log('No problems and no axe violations.');
