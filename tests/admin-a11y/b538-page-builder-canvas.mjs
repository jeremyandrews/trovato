// B538: the page builder canvas renders through the kernel, in a frame styled
// like the site. Not part of `npm test`; run by hand against a site seeded
// with `trovato generate` (1,000 items), once on the code before the change
// (B538_STAGE=before, counts only) and once after (screenshots and axe):
//
//   ADMIN_A11Y_BASE=http://localhost:3538 B538_STAGE=after node b538-page-builder-canvas.mjs
//
// The site's TEMPLATES_DIR ends with a directory holding a site override of
// `pb/summary-box.html` with a mistake in it (`{{ titel }}`), so a Summary Box
// fails to render: the third task's page holds one.
//
// It performs three tasks in a browser as gen_admin, counting clicks,
// keystrokes and drags:
//
//   1. add a Text block holding a level 2 heading, a bulleted list and a
//      table, and see it rendered in the canvas;
//   2. add a Call to action, change its background to Dark, and see the
//      site's colours for it in the canvas (compared with the published page);
//   3. open a page whose layout holds a component that fails to render: the
//      editor sees the placeholder naming it, a visitor the rest of the page.
//
// After the change it also takes the screenshots into
// docs/images/admin-ux/b538/ (1440 and 390 pixels, light and dark, and one
// full page each), runs axe on the edit form and the published pages (any
// violation fails the run) and does task 1 by keyboard alone. It prints the
// ids of the items it made; delete them with `trovato item delete` and check
// none is left.
import { chromium } from 'playwright';
import AxeBuilder from '@axe-core/playwright';
import { fileURLToPath } from 'node:url';

const BASE = process.env.ADMIN_A11Y_BASE || 'http://localhost:3538';
const PASSWORD = process.env.ADMIN_A11Y_PASSWORD || 'B538-walkthrough-only';
const ADMIN = process.env.ADMIN_A11Y_USER || 'gen_admin';
const STAGE = process.env.B538_STAGE || 'after';
const AFTER = STAGE === 'after';
const OUT = fileURLToPath(new URL('../../docs/images/admin-ux/b538/', import.meta.url));
const MARKDOWN = '## Opening hours\n\n- Guided tours\n- Live demos\n\n| Day | Time |\n| --- | --- |\n| Saturday | 10:00 |';
const TITLE = `B538 walkthrough ${Date.now()}`;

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
  async drag(page, name, type) {
    this.drags += 1;
    const source = page.locator('[class*="DrawerItem-name"]', { hasText: new RegExp(`^${name}$`) }).first();
    const canvas = canvasRoot(page);
    const zone = canvas.locator('[data-puck-dropzone]').first();
    const from = await source.boundingBox();
    const area = await zone.boundingBox();
    const placed = canvas.locator('[data-puck-component]');
    const count = await placed.count();
    const last = count ? await placed.last().boundingBox() : null;
    const y = last ? last.y + last.height + 15 : area.y + 30;
    await page.mouse.move(from.x + 20, from.y + 10);
    await page.mouse.down();
    await page.mouse.move(from.x + 60, from.y + 20, { steps: 5 });
    await page.mouse.move(area.x + area.width / 2, y, { steps: 20 });
    await page.mouse.up();
    await placed.nth(count).waitFor();
    await page.locator(`[data-page-builder] [id^="${type}-"]`).first().waitFor();
  }
  toString() {
    return `${this.clicks} clicks, ${this.keys} keystrokes, ${this.drags} drags`;
  }
}

/** The canvas: the frame after the change, the editor's own page before. */
function canvasRoot(page) {
  return AFTER ? page.frameLocator('#preview-frame') : page.locator('[data-page-builder]');
}

async function signIn(browser, name) {
  const context = await browser.newContext({ baseURL: BASE, viewport: { width: 1440, height: 900 } });
  const page = await context.newPage();
  await page.goto('/user/login');
  await page.locator('#username').fill(name);
  await page.locator('#password').fill(PASSWORD);
  await Promise.all([
    page.waitForURL((url) => !url.pathname.startsWith('/user/login')),
    page.click('form [type=submit]'),
  ]);
  return page;
}

const panel = (page, name) => page.locator(`[data-page-builder] [name="${name}"]`).first();

async function shoot(page, name, { scroll, element } = {}) {
  if (!AFTER) return;
  for (const colorScheme of ['light', 'dark']) {
    await page.emulateMedia({ colorScheme });
    for (const width of [1440, 390]) {
      await page.setViewportSize({ width, height: 900 });
      if (scroll) await page.locator(scroll).first().scrollIntoViewIfNeeded();
      await page.waitForTimeout(400);
      const target = element ? page.locator(element).first() : page;
      await target.screenshot({ path: `${OUT}${name}-${colorScheme}-${width}.png` });
    }
  }
  await page.emulateMedia({ colorScheme: 'light' });
  await page.setViewportSize({ width: 1440, height: 900 });
  await page.screenshot({ path: `${OUT}${name}-full.png`, fullPage: true });
}

const failures = [];
const notes = [];
/** What the walkthrough found wrong besides axe: each fails the run. */
const problems = [];

async function axe(page, screen) {
  if (!AFTER) return;
  for (const colorScheme of ['light', 'dark']) {
    await page.emulateMedia({ colorScheme });
    const { violations } = await new AxeBuilder({ page })
      .withTags(['wcag2a', 'wcag2aa', 'wcag21a', 'wcag21aa', 'wcag22aa'])
      .analyze();
    for (const violation of violations) {
      for (const node of violation.nodes) {
        failures.push({ screen, colorScheme, id: violation.id, impact: violation.impact, target: node.target.join(' ') });
      }
    }
    notes.push(`axe ${screen} (${colorScheme}): ${violations.length} violations`);
  }
  await page.emulateMedia({ colorScheme: 'light' });
}

/** The computed background and text colour of the first `selector`. */
async function colours(locator) {
  return locator.first().evaluate((el) => {
    const s = getComputedStyle(el);
    return { background: s.backgroundColor, color: s.color, font: s.fontFamily.split(',')[0] };
  });
}

/** Create a Landing page holding `layout` through the item form's JSON write. */
async function createLanding(page, title, layout) {
  await page.goto('/item/add/landing_page');
  const token = await page.locator('meta[name="csrf-token"]').getAttribute('content');
  const response = await page.request.post('/item/add/landing_page', {
    headers: { 'Content-Type': 'application/json', 'X-CSRF-Token': token },
    data: { title, status: 1, fields: { layout } },
    maxRedirects: 0,
  });
  if (response.status() >= 400) throw new Error(`create ${response.status()} ${await response.text()}`);
  const location = response.headers()['location'] ?? '';
  const body = location ? '' : await response.text();
  const id = (location.match(/[0-9a-f-]{36}/) ?? body.match(/[0-9a-f-]{36}/) ?? [])[0];
  if (!id) throw new Error(`no id in ${location} ${body.slice(0, 200)}`);
  return id;
}

const browser = await chromium.launch();
const counts = {};
const made = [];
try {
  const page = await signIn(browser, ADMIN);
  page.on('pageerror', (e) => notes.push(`page error: ${e.message}`));

  // 1. A Text block with a heading, a list and a table, seen rendered.
  {
    const tally = new Tally();
    await page.goto('/admin');
    await tally.click(page.getByRole('link', { name: 'Add Landing page' }));
    await page.locator('[class*="DrawerItem-name"]').first().waitFor();
    await tally.type(page.locator('#title'), TITLE);
    await tally.drag(page, 'Text', 'TextBlock');
    await tally.replace(page, page.locator('[data-page-builder] textarea').first(), MARKDOWN);
    if (AFTER) {
      await canvasRoot(page).locator('.pb-text-block h2', { hasText: 'Opening hours' }).waitFor();
      await canvasRoot(page).locator('.pb-text-block table td', { hasText: 'Saturday' }).waitFor();
    } else {
      // Before: the canvas shows the Markdown source; the rendering is one
      // more click away, under the field.
      await tally.click(page.locator('[data-page-builder] button', { hasText: /^Preview$/ }).first());
      await page.locator('.pb-rich-text-preview h2', { hasText: 'Opening hours' }).waitFor();
    }
    counts.text = tally.toString();
  }

  // 2. A Call to action on a dark background, seen in the site's colours.
  {
    const tally = new Tally();
    await tally.drag(page, 'Call to Action', 'Cta');
    await tally.replace(page, panel(page, 'heading'), 'Book your visit');
    await tally.select(page.locator('[data-page-builder] select[id$="_select_background"]').first(), { label: 'Dark' });
    const cta = canvasRoot(page).locator('.pb-cta.pb-bg--dark');
    await cta.waitFor();
    await page.waitForTimeout(800);
    counts.cta = tally.toString();
    counts.ctaCanvas = await colours(cta);
    // Before the change the canvas shows the Markdown source in a paragraph.
    counts.textCanvasFont = await colours(canvasRoot(page).locator('.pb-text-block').locator('h2, p'));
    counts.textCanvasShows = (await canvasRoot(page).locator('.pb-text-block').first().innerText()).split('\n')[0];
    await shoot(page, 'canvas', { scroll: '[data-page-builder]' });
    await axe(page, 'Landing page form, canvas filled');
    await Promise.all([
      page.waitForURL((url) => !url.pathname.includes('/add/')),
      page.getByRole('button', { name: 'Save' }).click(),
    ]);
    const itemPath = new URL(page.url()).pathname;
    const id = (itemPath.match(/[0-9a-f-]{36}/) ?? [])[0];
    made.push(id);
    await page.goto(`/item/${id}`);
    counts.ctaPublished = await colours(page.locator('.pb-cta.pb-bg--dark'));
    counts.textPublishedFont = await colours(page.locator('.pb-text-block h2'));
    if (AFTER) {
      // The canvas is the page: the same colours and font, or the run fails.
      for (const [what, canvasLook, publishedLook] of [
        ['call to action', counts.ctaCanvas, counts.ctaPublished],
        ['text block heading', counts.textCanvasFont, counts.textPublishedFont],
      ]) {
        if (JSON.stringify(canvasLook) !== JSON.stringify(publishedLook)) {
          problems.push(`the canvas ${what} looks ${JSON.stringify(canvasLook)}, the page ${JSON.stringify(publishedLook)}`);
        }
      }
    }
    await shoot(page, 'published');
    await axe(page, 'Published Landing page');
  }

  // 3. A page holding a component that fails to render.
  {
    const id = await createLanding(page, `${TITLE} failing`, {
      root: { title: '' },
      content: [
        { type: 'Hero', props: { id: 'Hero-b538', title: 'Spring open house', variant: 'standard', headingLevel: 2 } },
        { type: 'SummaryBox', props: { id: 'SummaryBox-b538', title: 'At a glance', variant: 'info', headingLevel: 3 } },
        { type: 'TextBlock', props: { id: 'TextBlock-b538', content: 'Doors open at **ten**.' } },
      ],
    });
    made.push(id);
    const tally = new Tally();
    await page.goto('/admin');
    await tally.click(page.locator('a[href="/admin/content/overview"]:visible').first());
    await tally.click(page.locator('a[href="/admin/content"]:visible').first());
    await tally.click(page.locator(`main a:visible[href="/admin/content/${id}/edit"]`, { hasText: /^Edit$/ }));
    await page.locator('[class*="DrawerItem-name"]').first().waitFor();
    const canvas = canvasRoot(page);
    if (AFTER) {
      await canvas.locator('.pb-render-error', { hasText: 'The Summary Box component could not be shown.' }).waitFor();
      await canvas.locator('.pb-hero__title', { hasText: 'Spring open house' }).waitFor();
      await canvas.locator('.pb-text-block strong', { hasText: 'ten' }).waitFor();
    } else {
      await canvas.locator('[data-puck-component]').nth(2).waitFor();
    }
    counts.failingEditor = tally.toString();
    counts.failingCanvas = (await canvas.locator('.pb-render-error').count()) ? 'placeholder naming Summary Box' : 'no placeholder';
    await shoot(page, 'placeholder-canvas', { scroll: '[data-page-builder]' });
    await axe(page, 'Landing page form, failing component');
    await page.goto(`/item/${id}`);
    counts.failingEditorPublished = (await page.locator('.pb-render-error').count()) ? 'placeholder' : 'no placeholder';
    await shoot(page, 'placeholder-published');

    const visitorContext = await browser.newContext({ baseURL: BASE, viewport: { width: 1440, height: 900 } });
    const visitor = await visitorContext.newPage();
    await visitor.goto(`/item/${id}`);
    const html = await visitor.content();
    counts.failingVisitor = {
      hero: html.includes('Spring open house'),
      text: html.includes('<strong>ten</strong>'),
      placeholder: html.includes('pb-render-error'),
    };
    if (AFTER && (!counts.failingVisitor.hero || !counts.failingVisitor.text || counts.failingVisitor.placeholder)) {
      throw new Error(`the visitor's page is wrong: ${JSON.stringify(counts.failingVisitor)}`);
    }
    await shoot(visitor, 'visitor');
    await axe(visitor, 'Published page with a failing component, visitor');
    await visitorContext.close();
  }

  // Task 1 by keyboard alone (after only).
  if (AFTER) {
    const tally = new Tally();
    await page.goto('/item/add/landing_page');
    await page.locator('[class*="DrawerItem-name"]').first().waitFor();
    await page.locator('#title').focus();
    tally.keys += 1;
    await page.keyboard.type(`${TITLE} keyboard`);
    tally.keys += `${TITLE} keyboard`.length;
    // Tab to the Text drawer item and press Enter.
    const add = page.getByTestId('drawer-item:TextBlock');
    let steps = 0;
    while (steps < 120 && !(await add.evaluate((el) => el === document.activeElement))) {
      await tally.press(page, 'Tab');
      steps += 1;
    }
    notes.push(`keyboard: ${steps} tabs to the Text drawer item`);
    if (!(await add.evaluate((el) => el === document.activeElement))) {
      problems.push('keyboard: Tab never reached the Text drawer item');
    }
    await tally.press(page, 'Enter');
    const placed = await page.locator('[data-page-builder] [id^="TextBlock-"]').first().waitFor({ timeout: 5000 }).then(() => true, () => false);
    counts.keyboard = `${tally.toString()}; text block placed: ${placed}`;
    if (!placed) problems.push('keyboard: Enter on the Text drawer item placed no Text block');
    if (placed) {
      // Tab on to the Text block's field.
      const field = page.locator('[data-page-builder] textarea').first();
      let tabs = 0;
      while (tabs < 60 && !(await field.evaluate((el) => el === document.activeElement))) {
        await tally.press(page, 'Tab');
        tabs += 1;
      }
      notes.push(`keyboard: ${tabs} tabs from the drawer item to the Markdown field`);
      if (!(await field.evaluate((el) => el === document.activeElement))) {
        problems.push('keyboard: Tab never reached the Markdown field');
      }
      await tally.press(page, 'ControlOrMeta+A');
      await page.keyboard.type(MARKDOWN);
      tally.keys += MARKDOWN.length;
      const rendered = await canvasRoot(page).locator('.pb-text-block table').waitFor({ timeout: 5000 }).then(() => true, () => false);
      counts.keyboard = `${tally.toString()}; rendered in the canvas: ${rendered}`;
      if (!rendered) problems.push('keyboard: the Markdown table was not rendered in the canvas');
    }
  }

  await page.context().close();
} finally {
  await browser.close();
}

// The items made, for the caller to delete (`trovato item delete <id>`)
// and check none is left.
console.log(JSON.stringify({ stage: STAGE, counts, notes, made }, null, 2));
if (problems.length) {
  console.log('Problems:');
  console.log(problems.join('\n'));
  process.exitCode = 1;
}
if (failures.length) {
  console.log('Violations:');
  console.log(JSON.stringify(failures, null, 2));
  process.exitCode = 1;
} else if (AFTER) {
  console.log('No axe violations.');
}
