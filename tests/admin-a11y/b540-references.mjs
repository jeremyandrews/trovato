// B540: page builder references through lenses, gather arguments and the
// "as listed" order. Not part of `npm test`; run by hand against a site
// seeded with `trovato generate --items 1000`, where:
//
//   - the Blog post type has a File field `field_image` ("Image");
//   - the Landing page type has a tag reference `field_featured_tag`
//     ("Featured tag").
//
//   ADMIN_A11Y_BASE=http://localhost:3540 node b540-references.mjs
//
// Setup, not counted: three posts get an image each (the item form's file
// widget). Then, as gen_admin, counting clicks, keystrokes and drags:
//
//   1. in a new Landing page, add a Card Grid of three hand picked posts
//      shown as cards with their images; and, for comparison, the same three
//      cards typed by hand (title, text, image URL, alt text, link), the
//      only way before;
//   2. give the page a featured tag, and add a listing of the Blog gather
//      filtered by it: the argument "Tag" read from this page's field;
//   3. in the gather builder, make a gather of three named posts in the
//      order listed.
//
// Tasks 2 and 3 have no count before: a page builder listing could not be
// filtered by its page's field, nor a gather keep the order its ids were
// listed in, before this change. Task 3 types the three ids; finding them
// (each post's address) is not counted.
//
// It takes the screenshots into docs/images/admin-ux/b540/ (1440 and 390
// pixels, light and dark, and one full page each) and runs axe on every
// screen it shows; any violation fails the run. It prints the ids of what it
// made; delete them with `trovato item delete` and the gather from its page.
import { chromium } from 'playwright';
import AxeBuilder from '@axe-core/playwright';
import { fileURLToPath } from 'node:url';

const BASE = process.env.ADMIN_A11Y_BASE || 'http://localhost:3540';
const PASSWORD = process.env.ADMIN_A11Y_PASSWORD || 'B540-walkthrough-only';
const ADMIN = process.env.ADMIN_A11Y_USER || 'gen_admin';
const OUT = fileURLToPath(new URL('../../docs/images/admin-ux/b540/', import.meta.url));
const PHOTOS = ['photo-13.jpg', 'sailing-01.jpg', 'sailing-06.jpg'].map((name) =>
  fileURLToPath(new URL(`../../assets/demo/${name}`, import.meta.url)),
);
// Three posts the generator always writes, by the start of their titles.
const POSTS = (process.env.B540_POSTS || 'Post 11:|Post 12:|Post 13:').split('|');
const TAG = process.env.B540_TAG || 'Topic 1';
// Four digits naming this run's gather, so a second run saves its own.
const RUN = String(1000 + Math.floor(Math.random() * 9000));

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
  /** Pick `value` in a native select: one click opens it, one chooses. */
  async choose(locator, value) {
    this.clicks += 2;
    await locator.selectOption(value);
  }
  /**
   * Add the component `type` to the end of the page, as dragging it from the
   * drawer does, and wait for the field panel to show it. Counted as one
   * drag; done by the editor's keyboard path (Enter on the drawer item),
   * since a pointer drag does not register in headless Chromium here.
   */
  async drag(page, name, type) {
    this.drags += 1;
    const item = page.getByTestId(`drawer-item:${type}`);
    await item.focus();
    await page.keyboard.press('Enter');
    await page.locator(`[data-page-builder] [id^="${type}-"]`).first().waitFor();
  }
  toString() {
    return `${this.clicks} clicks, ${this.keys} keystrokes, ${this.drags} drags`;
  }
}

async function signIn(browser) {
  const context = await browser.newContext({ baseURL: BASE, viewport: { width: 1440, height: 900 } });
  const page = await context.newPage();
  await page.goto('/user/login');
  await page.locator('#username').fill(ADMIN);
  await page.locator('#password').fill(PASSWORD);
  await Promise.all([
    page.waitForURL((url) => !url.pathname.startsWith('/user/login')),
    page.click('form [type=submit]'),
  ]);
  return page;
}

async function shoot(page, name, { scroll } = {}) {
  for (const colorScheme of ['light', 'dark']) {
    await page.emulateMedia({ colorScheme });
    for (const width of [1440, 390]) {
      await page.setViewportSize({ width, height: 900 });
      if (scroll) await page.locator(scroll).first().scrollIntoViewIfNeeded();
      await page.waitForTimeout(300);
      await page.screenshot({ path: `${OUT}${name}-${colorScheme}-${width}.png` });
    }
  }
  await page.emulateMedia({ colorScheme: 'light' });
  await page.setViewportSize({ width: 1440, height: 900 });
  await page.screenshot({ path: `${OUT}${name}-full.png`, fullPage: true });
}

const failures = [];
const axeRuns = [];

async function axe(page, screen) {
  for (const colorScheme of ['light', 'dark']) {
    await page.emulateMedia({ colorScheme });
    const { violations, passes } = await new AxeBuilder({ page })
      .withTags(['wcag2a', 'wcag2aa', 'wcag21a', 'wcag21aa', 'wcag22aa'])
      .analyze();
    axeRuns.push({ screen, colorScheme, violations: violations.length, passes: passes.length });
    for (const violation of violations) {
      for (const node of violation.nodes) {
        failures.push({ screen, colorScheme, id: violation.id, impact: violation.impact, target: node.target.join(' '), summary: node.failureSummary });
      }
    }
  }
  await page.emulateMedia({ colorScheme: 'light' });
}

/** The post whose title starts with `prefix`: `{ id, title }`. */
async function post(page, prefix) {
  const params = new URLSearchParams({ type: 'blog', q: prefix, per_page: '10' });
  const answer = await (await page.request.get(`/api/v1/items/autocomplete?${params}`)).json();
  const found = answer.data.find((c) => c.title.startsWith(prefix));
  if (!found) throw new Error(`no post titled ${prefix}`);
  return found;
}

/** The Card Grid's cards array field in the field panel. */
const cardsField = (page) => page.locator('[data-page-builder] [class*="ArrayField"]').first();

/** Add one card to the Card Grid and open it. */
async function addCard(page, tally) {
  const field = cardsField(page);
  const before = await field.locator('[class*="ArrayFieldItem-summary"]').count();
  await tally.click(field.locator('[class*="ArrayField-addButton"]').first());
  const items = field.locator('[class*="ArrayFieldItem-summary"]');
  await items.nth(before).waitFor();
  // A new entry opens in Puck; open it if it did not.
  const body = field.locator('[class*="ArrayFieldItem--isExpanded"]');
  if ((await body.count()) === 0) await tally.click(items.nth(before));
}

const browser = await chromium.launch();
const counts = {};
const made = { items: [], gather: null };
try {
  const page = await signIn(browser);
  const picks = [];
  for (const prefix of POSTS) picks.push(await post(page, prefix));

  // Setup: an image on each picked post (not counted).
  for (const [i, pick] of picks.entries()) {
    await page.goto(`/admin/content/${pick.id}/edit`);
    await page.locator('#field_image-file').setInputFiles(PHOTOS[i]);
    await page.waitForFunction(() => document.querySelector('#field_image')?.value);
    await Promise.all([
      page.waitForURL((url) => !url.pathname.endsWith('/edit')),
      page.getByRole('button', { name: 'Save' }).click(),
    ]);
  }

  // 1, before: three cards typed by hand.
  {
    const tally = new Tally();
    await page.goto('/admin');
    await tally.click(page.getByRole('link', { name: 'Add Landing page' }));
    await page.locator('[class*="DrawerItem-name"]').first().waitFor();
    await tally.type(page.locator('#title'), 'Picked posts by hand');
    await tally.drag(page, 'Card Grid', 'CardGrid');
    for (const [i, pick] of picks.entries()) {
      await addCard(page, tally);
      const open = cardsField(page).locator('[class*="ArrayFieldItem--isExpanded"]').last();
      const input = (name) => open.locator(`[name$="${name}"]`).first();
      await tally.type(input('title'), pick.title);
      await tally.type(input('body'), 'A short summary of the post.');
      await tally.type(input('image_url'), `/files/picked-${i + 1}.jpg`);
      await tally.type(input('image_alt'), `Photo for ${pick.title}`);
      await tally.type(input('link_url'), `/item/${pick.id}`);
      await tally.click(cardsField(page).locator('[class*="ArrayFieldItem-summary"]').nth(i));
    }
    // Saved, as the count after is: the same endpoint for both.
    await Promise.all([
      page.waitForURL((url) => !url.pathname.includes('/add/')),
      tally.click(page.getByRole('button', { name: 'Save' })),
    ]);
    counts.task1_before = tally.toString();
    made.items.push(new URL(page.url()).pathname.split('/').pop());
  }

  // 1. Three hand picked posts as cards with their images.
  let itemPath;
  {
    const tally = new Tally();
    await page.goto('/admin');
    await tally.click(page.getByRole('link', { name: 'Add Landing page' }));
    await page.locator('[class*="DrawerItem-name"]').first().waitFor();
    await axe(page, 'Landing page form, empty');
    await tally.type(page.locator('#title'), 'Picked for you');
    await tally.drag(page, 'Card Grid', 'CardGrid');
    for (const [i, pick] of picks.entries()) {
      await addCard(page, tally);
      const open = cardsField(page).locator('[class*="ArrayFieldItem--isExpanded"]').last();
      await tally.choose(open.getByLabel('Item: content type'), 'blog');
      await tally.type(open.getByLabel('Item: search by title'), POSTS[i]);
      await tally.click(open.getByRole('button', { name: pick.title }));
      if (i === 0) {
        await shoot(page, 'editor-item-reference', { scroll: '[data-page-builder] [class*="ArrayField"]' });
        await axe(page, 'Card Grid, an item reference and the lens choice');
      }
      await tally.click(cardsField(page).locator('[class*="ArrayFieldItem-summary"]').nth(i));
    }
    await shoot(page, 'editor-lens', { scroll: 'text=Show picked items as' });
    counts.task1 = tally.toString();
    await Promise.all([
      page.waitForURL((url) => !url.pathname.includes('/add/')),
      tally.click(page.getByRole('button', { name: 'Save' })),
    ]);
    counts.task1 = tally.toString();
    itemPath = new URL(page.url()).pathname;
    const html = await page.content();
    for (const pick of picks) {
      if (!html.includes(pick.title)) throw new Error(`the page lacks the card for ${pick.title}`);
    }
    if ((html.match(/class="pb-card pb-card--item"/g) || []).length !== 3) throw new Error('three item cards');
    if (!/pb-card--item">\s*<article class="lens lens--card[^]*?<img/.test(html)) throw new Error('a card has no image');
    await shoot(page, 'published-cards', { scroll: '.pb-cards' });
    await axe(page, 'Published page, cards');
  }
  const itemId = itemPath.split('/').pop();
  made.items.push(itemId);

  // 2. A listing of the Blog gather filtered by this page's featured tag.
  {
    const tally = new Tally();
    tally.clicks += 1;
    await page.goto(`/admin/content/${itemId}/edit`);
    await page.locator('[data-page-builder] [class*="DrawerItem-name"], [class*="DrawerItem-name"]').first().waitFor();
    // The featured tag: the item form's tag widget.
    const tag = page.locator('#field_featured_tag_autocomplete');
    await tally.type(tag, TAG);
    await tally.click(page.locator('#field_featured_tag_results').getByText(TAG, { exact: true }).first());
    await page.waitForFunction(() => document.querySelector('#field_featured_tag')?.value);
    // The Card Grid's listing: select it on the canvas, then its gather.
    await tally.click(page.frameLocator('#preview-frame').locator('[data-puck-component]').first());
    const gather = page.getByLabel('Gather listing: gather');
    await tally.choose(gather, 'blog_listing');
    const fromField = page.getByRole('radio', { name: "From this page's field" }).nth(1);
    await tally.click(fromField);
    await page.getByLabel('Field for Tag').waitFor();
    await shoot(page, 'editor-gather-arguments', { scroll: '[data-page-builder] fieldset' });
    await axe(page, 'Card Grid, the gather arguments');
    await Promise.all([
      page.waitForURL((url) => !url.pathname.endsWith('/edit')),
      tally.click(page.getByRole('button', { name: 'Save' })),
    ]);
    counts.task2 = tally.toString();
    const html = await page.content();
    if (!html.includes('pb-cards__listing')) throw new Error('no listing');
    const listing = await page.locator('.pb-cards__listing').innerText();
    if (!/Post \d+:/.test(listing)) throw new Error(`the listing shows no post: ${listing.slice(0, 200)}`);
    // Every post the listing shows is tagged TAG on its own page: a listing
    // that ignored the argument would show the newest posts, most of them
    // tagged otherwise.
    const links = await page
      .locator('.pb-cards__listing a[href]')
      .evaluateAll((as) => [...new Set(as.filter((a) => /Post \d+:/.test(a.textContent)).map((a) => a.getAttribute('href')))]);
    if (links.length === 0) throw new Error('the listing links no post');
    const tagged = new RegExp(`>\\s*${TAG.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')}\\s*<`);
    for (const href of links) {
      const body = await (await page.request.get(href)).text();
      if (!tagged.test(body)) throw new Error(`${href} is listed but not tagged ${TAG}`);
    }
    counts.task2_listing = `${links.length} posts, each tagged ${TAG} on its own page`;
    await shoot(page, 'published-listing', { scroll: '.pb-cards__listing' });
    await axe(page, 'Published page, filtered listing');
  }

  // 3. A gather of three named posts, in the order listed.
  {
    const tally = new Tally();
    await page.goto('/admin/gather');
    await tally.click(page.getByRole('link', { name: /Create|Add gather/i }).first());
    await tally.type(page.locator('#label'), 'Editor picks');
    if (!(await page.locator('#query_id').inputValue())) await tally.type(page.locator('#query_id'), `editor_picks_${RUN}`);
    await tally.click(page.locator('#add-filter'));
    const filter = page.locator('.gather-block-row--filter').last();
    await tally.type(filter.locator('[data-role="field-name"]'), 'id');
    await tally.choose(filter.locator('select').first(), 'in');
    const list = filter.locator('[data-role="value-list"]');
    const listed = [picks[2], picks[0], picks[1]];
    await tally.type(list, listed.map((p) => p.id).join('\n'));
    await tally.click(page.locator('#add-sort'));
    const sort = page.locator('.gather-block-row--sort').last();
    await tally.type(sort.locator('[data-role="field-name"]'), 'id');
    await tally.choose(sort.locator('[data-role="sort-direction"]'), 'listed');
    await shoot(page, 'gather-builder-listed', { scroll: '#sorts-section' });
    await axe(page, 'Gather builder, In the order listed');
    await tally.click(page.getByRole('button', { name: /^(Save|Create)/ }).first());
    await page.waitForLoadState('load');
    if (new URL(page.url()).pathname.endsWith('/create')) {
      const errors = await page.locator('[role="alert"], .messages, .form-item__error').allTextContents();
      throw new Error('the gather was not saved: ' + errors.join(' / '));
    }
    counts.task3 = tally.toString();
    const id = `editor_picks_${RUN}`;
    made.gather = id;
    const answer = await (await page.request.get(`/api/v1/query/${id}/execute`)).json();
    const rows = answer.items || answer.data || [];
    const got = rows.map((r) => r.id).join(', ');
    const want = listed.map((p) => p.id).join(', ');
    counts.task3_order = got === want ? 'rows in the order listed (c, a, b)' : `wrong order: ${got}`;
    if (got !== want) throw new Error(`the gather's rows are ${got}, not ${want}`);
  }
  await page.context().close();
} finally {
  await browser.close();
}

console.log(JSON.stringify({ made, counts, axe: axeRuns }, null, 2));
if (failures.length) {
  console.log('Violations:');
  console.log(JSON.stringify(failures, null, 2));
  process.exitCode = 1;
} else {
  console.log('No violations.');
}
