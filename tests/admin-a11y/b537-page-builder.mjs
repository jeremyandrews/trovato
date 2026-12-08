// B537: the page builder on a fresh install. Not part of `npm test`; run by
// hand against a site seeded with `trovato generate` (1,000 items) where two
// accounts exist besides gen_admin:
//
//   B537_AUTHOR  a role holding `create landing_page content`,
//                `edit own landing_page`, `use page builder` and
//                `publish content`
//   B537_EDITOR  a role holding `edit any content` and not
//                `use page builder`
//
//   ADMIN_A11Y_BASE=http://localhost:3537 node b537-page-builder.mjs
//
// It performs three tasks in a browser, counting clicks, keystrokes and drags:
//
//   1. the author composes a Landing page (Hero, a Text block holding a
//      heading and a list, a Call to action) and publishes it;
//   2. the administrator adds a "Page layout" field to Basic Page from the
//      field UI;
//   3. the editor without `use page builder` retitles the Landing page, and
//      its layout is unchanged.
//
// Then it takes the screenshots (1440 and 390 pixels, light and dark, and one
// full page each) into docs/images/admin-ux/b537/ and runs axe on every screen
// it shows. Puck's editor markup is rebuilt by B538; the violations it
// raises today are listed in KNOWN_EDITOR below and expected, and any other
// violation fails the run.
import { chromium } from 'playwright';
import AxeBuilder from '@axe-core/playwright';
import { fileURLToPath } from 'node:url';

const BASE = process.env.ADMIN_A11Y_BASE || 'http://localhost:3537';
const PASSWORD = process.env.ADMIN_A11Y_PASSWORD || 'B537-walkthrough-only';
const ADMIN = process.env.ADMIN_A11Y_USER || 'gen_admin';
const AUTHOR = process.env.B537_AUTHOR || 'b537_author';
const EDITOR = process.env.B537_EDITOR || 'b537_copy';
const OUT = fileURLToPath(new URL('../../docs/images/admin-ux/b537/', import.meta.url));

// Violations in Puck's own editor markup (the canvas, its field panel, the
// component drawer and the outline), owned by B538, the canvas rebuild,
// which replaces that markup. Each is a rule id and the element it is
// reported on; a node counts as known only when it is that element and sits
// inside the editor (`[data-page-builder]`). Any other node, of these rules
// or another, is a failure.
const KNOWN_EDITOR = [
  // owned by B538, canvas rebuild: a canvas component is a selectable
  // wrapper (`[data-puck-component]`) holding the component's own link.
  { id: 'nested-interactive', selector: '[data-puck-component]' },
  // owned by B538, canvas rebuild: the Text block's Markdown textarea in the
  // field panel has no label.
  { id: 'label', selector: 'textarea' },
  // owned by B538, canvas rebuild: the canvas loader is a span carrying
  // aria-label with no role.
  { id: 'aria-prohibited-attr', selector: '[class*="_Loader_"]' },
  // owned by B538, canvas rebuild: the drawer's category headings
  // ("layout", "content", "media") are grey on grey, 4.35:1.
  { id: 'color-contrast', selector: 'button[title^="Collapse"] *' },
  // owned by B538, canvas rebuild: the empty outline is a list holding a
  // div ("No items").
  { id: 'list', selector: '[class*="_LayerTree_"]' },
];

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
  /** Replace what a field holds: click, select all, type. */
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
  /**
   * Drag the component labelled `name` (stored as `type`) from the drawer to
   * the end of the page, and wait for the field panel to show it.
   */
  async drag(page, name, type) {
    this.drags += 1;
    const source = page
      .locator('[class*="DrawerItem-name"]', { hasText: new RegExp(`^${name}$`) })
      .first();
    const zone = page.locator('[data-puck-dropzone]').first();
    const from = await source.boundingBox();
    const area = await zone.boundingBox();
    const placed = page.locator('[data-puck-component]');
    const count = await placed.count();
    const last = count ? await placed.last().boundingBox() : null;
    const y = last ? last.y + last.height + 20 : area.y + 40;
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

/** The field panel input `name` of the selected component. */
const panel = (page, name) => page.locator(`[data-page-builder] [name="${name}"]`).first();

async function shoot(page, name, { scroll } = {}) {
  for (const colorScheme of ['light', 'dark']) {
    await page.emulateMedia({ colorScheme });
    for (const width of [1440, 390]) {
      await page.setViewportSize({ width, height: 900 });
      if (scroll) await page.locator(scroll).first().scrollIntoViewIfNeeded();
      await page.screenshot({ path: `${OUT}${name}-${colorScheme}-${width}.png` });
    }
  }
  await page.emulateMedia({ colorScheme: 'light' });
  await page.setViewportSize({ width: 1440, height: 900 });
  await page.screenshot({ path: `${OUT}${name}-full.png`, fullPage: true });
}

const failures = [];
const baseline = [];

async function axe(page, screen) {
  for (const colorScheme of ['light', 'dark']) {
    await page.emulateMedia({ colorScheme });
    const { violations } = await new AxeBuilder({ page })
      .withTags(['wcag2a', 'wcag2aa', 'wcag21a', 'wcag21aa', 'wcag22aa'])
      .analyze();
    for (const violation of violations) {
      for (const node of violation.nodes) {
        const target = node.target.join(' ');
        const rule = KNOWN_EDITOR.find((k) => k.id === violation.id);
        const known =
          rule !== undefined &&
          (await page.evaluate(
            ([selector, kind]) => {
              const element = document.querySelector(selector);
              return Boolean(element?.matches(kind) && element.closest('[data-page-builder]'));
            },
            [target, rule.selector],
          ));
        const row = { screen, colorScheme, id: violation.id, impact: violation.impact, target };
        (known ? baseline : failures).push(row);
      }
    }
  }
  await page.emulateMedia({ colorScheme: 'light' });
}

const browser = await chromium.launch();
const counts = {};
let itemPath;
let itemId;
try {
  // 1. The author composes and publishes a Landing page.
  {
    const page = await signIn(browser, AUTHOR);
    const tally = new Tally();
    await page.goto('/admin');
    await tally.click(page.getByRole('link', { name: 'Add Landing page' }));
    await page.locator('[class*="DrawerItem-name"]').first().waitFor();
    await axe(page, 'Landing page form, empty');
    await tally.type(page.locator('#title'), 'Spring open house');
    await tally.drag(page, 'Hero Section', 'Hero');
    await tally.replace(page, panel(page, 'title'), 'Spring open house');
    await tally.drag(page, 'Text', 'TextBlock');
    await tally.replace(
      page,
      page.locator('[data-page-builder] textarea').first(),
      '## What to expect\n\n- Guided tours\n- Live demos',
    );
    await tally.drag(page, 'Call to Action', 'Cta');
    await tally.replace(page, panel(page, 'heading'), 'Book your visit');
    await tally.replace(page, panel(page, 'buttonText'), 'Book now');
    await tally.replace(page, panel(page, 'buttonUrl'), '/contact');
    await shoot(page, 'editor', { scroll: '[data-page-builder]' });
    await axe(page, 'Landing page form, editor');
    await Promise.all([page.waitForURL((url) => !url.pathname.includes('/add/')), tally.click(page.getByRole('button', { name: 'Save' }))]);
    itemPath = new URL(page.url()).pathname;
    itemId = itemPath.split('/').pop();
    if (!/^[0-9a-f-]{36}$/.test(itemId)) throw new Error(`saved to ${itemPath}`);
    const html = await page.content();
    for (const text of ['Spring open house', '>What to expect</h2>', '<li>Guided tours</li>', 'Book now']) {
      if (!html.includes(text)) throw new Error(`the published page lacks "${text}"`);
    }
    counts.compose = tally.toString();
    await shoot(page, 'published');
    await axe(page, 'Published Landing page');
    await page.context().close();
  }

  // 2. The administrator adds a Page layout field to Basic Page.
  {
    const page = await signIn(browser, ADMIN);
    const tally = new Tally();
    await page.goto('/admin');
    await tally.click(page.locator('a:visible', { hasText: /^Structure$/ }).first());
    await tally.click(page.locator('main a:visible', { hasText: /^Content types$/ }).first());
    await tally.click(page.locator('a[href="/admin/structure/types/page/fields"]:visible').first());
    await tally.type(page.locator('#label'), 'Page layout');
    await page.locator('#name').evaluate((input) => input.value).then((value) => {
      if (value !== 'field_page_layout') throw new Error(`machine name ${value}`);
    });
    // A native select: one click opens it, one picks the choice.
    await tally.click(page.locator('#field_type'));
    tally.clicks += 1;
    await page.locator('#field_type').selectOption('page_builder');
    await shoot(page, 'add-field', { scroll: '#field_type' });
    await axe(page, 'Add field form');
    await tally.click(page.getByRole('button', { name: 'Add field' }));
    await page.getByRole('cell', { name: 'field_page_layout' }).first().waitFor();
    counts.addField = tally.toString();
    await page.context().close();
  }

  // 3. The editor without `use page builder` retitles the Landing page.
  {
    const page = await signIn(browser, EDITOR);
    const tally = new Tally();
    await page.goto(itemPath);
    const before = await page.locator('main').innerHTML();
    await page.goto('/admin');
    await tally.click(page.locator('a[href="/admin/content/overview"]:visible').first());
    await page.waitForURL('**/admin/content/overview');
    await tally.click(page.locator('a[href="/admin/content"]:visible').first());
    await page.waitForURL('**/admin/content');
    // The list is newest first: the page composed in task 1 is the first row.
    await tally.click(
      page.locator(`main a:visible[href="/admin/content/${itemId}/edit"]`, { hasText: /^Edit$/ }),
    );
    await page.getByText('You do not have permission to edit this layout.').waitFor();
    if (await page.locator('[data-page-builder]').count()) throw new Error('the editor was offered');
    await shoot(page, 'read-only', { scroll: 'textarea[disabled]' });
    await axe(page, 'Landing page form, read only layout');
    await tally.replace(page, page.locator('#title'), 'Spring open house 2027');
    await Promise.all([
      page.waitForURL((url) => !url.pathname.endsWith('/edit')),
      tally.click(page.getByRole('button', { name: 'Save' })),
    ]);
    counts.retitle = tally.toString();
    await page.goto(itemPath);
    const after = await page.locator('main').innerHTML();
    if (!after.includes('Spring open house 2027')) throw new Error('the title did not change');
    const layout = (html) => html.slice(html.indexOf('pb-'), html.lastIndexOf('Book now'));
    if (layout(before) !== layout(after)) throw new Error('the layout changed');
    await page.context().close();
  }
} finally {
  await browser.close();
}

console.log(JSON.stringify({ itemPath, counts }, null, 2));
console.log('Known editor violations (owned by B538):');
console.log(JSON.stringify(baseline, null, 2));
if (failures.length) {
  console.log('Violations:');
  console.log(JSON.stringify(failures, null, 2));
  process.exitCode = 1;
} else {
  console.log('No other violations.');
}
