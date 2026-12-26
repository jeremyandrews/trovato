// The usability walkthroughs of B529a: five tasks an editor or a site's owner
// does with a long text field, each click and key press counted, on a site
// from before the rich text editor and on one with it.
//
// Not part of `npm test`; run by hand against a site seeded with
// `trovato generate --items 1000` that also hosts a site named `stay` whose
// owner `stella` can sign in:
//
//   node b529a-walkthrough.mjs            the counts, as JSON
//   node b529a-walkthrough.mjs keyboard   the same tasks with no mouse
//   node b529a-walkthrough.mjs shots      axe and the screenshots
//
// Needs ADMIN_A11Y_BASE, ADMIN_A11Y_PASSWORD (gen_admin's), STAY_BASE,
// STAY_PASSWORD (stella's), and TROVATO, the binary, for the one step an
// operator takes: letting the owner role translate, add pages of the site's own type and use its
// text format, which it may not at first. The site needs Italian. Set
// BEFORE=1 for a site without the editor. It deletes what it makes, but for the
// page type, which no page of the administration deletes: run it on a site
// that is thrown away.
import { execFileSync } from 'node:child_process';
import { mkdirSync } from 'node:fs';
import { AxeBuilder } from '@axe-core/playwright';
import { chromium } from 'playwright';

const BASE = process.env.ADMIN_A11Y_BASE || 'http://localhost:3199';
const STAY = process.env.STAY_BASE || 'http://stay.sites.localhost:3199';
const TROVATO = process.env.TROVATO || '../../target/debug/trovato';
const BEFORE = Boolean(process.env.BEFORE);
const MODE = process.argv[2] || 'count';
const KEYBOARD = MODE === 'keyboard';
const OUT = '../../docs/images/admin-ux/b529a';
const TYPE = `b529a_house_${Date.now().toString(36)}`;
const FORMAT = 'b529a_page';

const GRANTED = [`create ${TYPE} content`, `use ${FORMAT}`, 'translate content'];

const operator = (verb, permission) => execFileSync(TROVATO, ['site', 'role', verb, 'stay', 'owner', '--permission', permission], { cwd: '../..', stdio: 'pipe' });

const HOUSE = {
  en: '<h2 id="rooms">Rooms</h2>\n<p>The house sleeps four. The garden is shared.</p>\n<dl>\n  <dt>Check in</dt>\n  <dd>From three</dd>\n  <dt>Pets</dt>\n  <dd>Welcome</dd>\n</dl>\n<h3 id="garden">Garden</h3>\n<p>Lemon trees &amp; a table.</p>\n',
  it: '<h2 id="rooms">Camere</h2>\n<p>La casa ospita quattro persone. Il giardino è comune.</p>\n<dl>\n  <dt>Arrivo</dt>\n  <dd>Dalle tre</dd>\n  <dt>Animali</dt>\n  <dd>Benvenuti</dd>\n</dl>\n<h3 id="garden">Giardino</h3>\n<p>Limoni &amp; un tavolo.</p>\n',
};

const assert = (ok, message) => {
  if (!ok) throw new Error(message);
};

/** One person at one page: every click and key press they make is counted. */
class Person {
  clicks = 0;
  keys = 0;
  constructor(page) {
    this.page = page;
  }
  async key(key, times = 1) {
    for (let i = 0; i < times; i++) await this.page.keyboard.press(key);
    this.keys += times;
  }
  async type(text) {
    await this.page.keyboard.type(text);
    this.keys += text.length;
  }
  /** Move the focus to `target` with Tab, and the arrow keys inside a toolbar. */
  async reach(target) {
    const has = () => target.evaluate((e) => e === document.activeElement || (e.type === 'radio' && document.activeElement?.name === e.name));
    const inToolbar = await target.evaluate((e) => Boolean(e.closest('[role=toolbar]')));
    const backwards = await target.evaluate((e) => Boolean(document.activeElement && document.activeElement !== document.body && e.compareDocumentPosition(document.activeElement) & Node.DOCUMENT_POSITION_FOLLOWING));
    for (let i = 0; i < 400; i++) {
      if (await has()) return;
      const here = inToolbar && (await target.evaluate((e) => e.closest('[role=toolbar]').contains(document.activeElement)));
      await this.key(here ? 'ArrowRight' : backwards ? 'Shift+Tab' : 'Tab');
    }
    throw new Error(`the keyboard does not reach ${target}`);
  }
  async press(target) {
    if (KEYBOARD) {
      await this.reach(target);
      const radio = await target.evaluate((e) => e.type === 'radio');
      if (!radio) await this.key('Enter');
      else while (!(await target.isChecked())) await this.key('ArrowDown');
    } else {
      await target.click();
      this.clicks++;
    }
  }
  /** Put the cursor in a text box. */
  async into(target) {
    if (KEYBOARD) await this.reach(target);
    else {
      await target.click();
      this.clicks++;
    }
  }
  /** Select `text` where it stands: one drag of the mouse, or arrow keys. */
  async select(target, text) {
    const plain = (await target.evaluate((e) => e.localName)) === 'textarea';
    if (!KEYBOARD) {
      this.clicks++;
      if (plain) {
        await target.evaluate((e, t) => {
          e.focus();
          e.setSelectionRange(e.value.indexOf(t), e.value.indexOf(t) + t.length);
        }, text);
        return;
      }
      const box = await target.evaluate((e, t) => {
        const walk = document.createTreeWalker(e, NodeFilter.SHOW_TEXT);
        while (walk.nextNode()) {
          const at = walk.currentNode.data.indexOf(t);
          if (at < 0) continue;
          const range = document.createRange();
          range.setStart(walk.currentNode, at);
          range.setEnd(walk.currentNode, at + t.length);
          walk.currentNode.parentElement.scrollIntoView({ block: 'center' });
          const [first, ...rest] = range.getClientRects();
          const last = rest.pop() ?? first;
          return { x: first.left, y: (first.top + first.bottom) / 2, X: last.right, Y: (last.top + last.bottom) / 2 };
        }
        return null;
      }, text);
      assert(box, `no "${text}" to select`);
      await this.page.mouse.move(box.x + 0.5, box.y);
      await this.page.mouse.down();
      await this.page.mouse.move(box.X, box.Y, { steps: 5 });
      await this.page.mouse.up();
      return;
    }
    await this.reach(target);
    await this.key('ControlOrMeta+ArrowUp');
    await this.key('ControlOrMeta+Home');
    for (let i = 0; i < 600; i++) {
      const at = await target.evaluate((e, t) => {
        if (e.localName === 'textarea') return e.value.slice(e.selectionStart).startsWith(t);
        const { focusNode: node, focusOffset: offset } = getSelection();
        return node?.nodeType === Node.TEXT_NODE && node.data.slice(offset).startsWith(t);
      }, text);
      if (at) {
        await this.key('Shift+ArrowRight', text.length);
        return;
      }
      await this.key('ArrowRight');
    }
    throw new Error(`the keyboard does not reach "${text}"`);
  }
  async save() {
    const button = this.page.locator('main form button[type=submit], main form input[type=submit]').filter({ visible: true });
    const save = button.and(this.page.getByRole('button', { name: /^Save( translation)?$/ })).first();
    await Promise.all([this.page.waitForNavigation(), this.press(save)]);
  }
}

async function login(page, base, name, password) {
  page.setDefaultTimeout(8000);
  await page.goto(`${base}/user/login`);
  await page.fill('#username', name);
  await page.fill('#password', password);
  await Promise.all([page.waitForURL((u) => !u.pathname.startsWith('/user/login')), page.click('form [type=submit]')]);
}

/** Fill the form at `path` and save it, uncounted: what a task starts from. */
async function setUp(page, path, fill) {
  await page.goto(path);
  await fill(page).catch(async (e) => {
    throw new Error(`${path}: ${(await page.locator('body').innerText()).slice(0, 500)}`, { cause: e });
  });
  // Sent as with no script: "Add field" posts in the background otherwise,
  // to an address that refuses a hosted site's owner.
  const button = page.locator('main button[type=submit], main input[type=submit]').first();
  const [answer] = await Promise.all([
    page.waitForResponse((r) => r.request().method() === 'POST'),
    button.evaluate((b) => HTMLFormElement.prototype.submit.call(b.form)),
  ]);
  assert(answer.status() < 400, `${path} answered ${answer.status()}`);
  await page.waitForLoadState('networkidle');
}

/** The body of the item at `path` as it is stored: what its form is sent. */
async function stored(page, path, name) {
  const html = await (await page.request.get(path)).text();
  return page.evaluate(([h, n]) => new DOMParser().parseFromString(h, 'text/html').querySelector(`textarea[name="${n}"]`).value, [html, name]);
}

const editor = (page, name) => (BEFORE ? page.locator(`textarea[name="${name}"]`) : page.getByRole('textbox', { name: /^(Body|body)/ }));
const tool = (page, name) => page.getByRole('toolbar').getByRole('button', { name, exact: true });

const confirm = (page, path) => setUp(page, path, async () => {});
const deleteItem = (page, edit) => confirm(page, edit.replace(/\/edit.*$/, '/delete'));

async function posts(page) {
  const hrefs = await (async () => {
    await page.goto(`${BASE}/admin/content?type=blog`);
    return page.locator('main a[href$="/edit"]').evaluateAll((links) => links.map((a) => a.href));
  })();
  assert(hrefs.length > 4, 'the site has generated posts');
  return hrefs;
}

const tasks = {
  async 'new post with a heading, bold, a list and a link'(page) {
    await page.goto(`${BASE}/admin/content/add/blog`);
    const title = `B529a walkthrough ${Date.now()}`;
    const me = new Person(page);
    await me.into(page.locator('#title'));
    await me.type(title);
    const body = editor(page, 'field_body');
    await me.into(body);
    if (BEFORE) {
      await me.type('<h2>Harbour walks</h2>\n<p>Bring <strong>good shoes</strong>.</p>\n<ul>\n<li>Pier</li>\n<li>Lock</li>\n<li>Beach</li>\n</ul>\n<p>See <a href="https://example.com">https://example.com</a></p>');
    } else {
      await me.press(tool(page, 'Heading 2'));
      await me.type('Harbour walks');
      await me.key('Enter');
      await me.type('Bring ');
      await me.key('ControlOrMeta+b');
      await me.type('good shoes');
      await me.key('ControlOrMeta+b');
      await me.type('.');
      await me.key('Enter');
      await me.press(tool(page, 'Bulleted list'));
      await me.type('Pier');
      await me.key('Enter');
      await me.type('Lock');
      await me.key('Enter');
      await me.type('Beach');
      await me.key('Enter', 2);
      await me.type('See ');
      await me.key('ControlOrMeta+k');
      await me.type('https://example.com');
      await me.key('Enter');
    }
    await me.save();
    await page.goto(`${BASE}/admin/content?q=${encodeURIComponent(title)}`);
    const edit = await page.locator('main a[href$="/edit"]').first().evaluate((a) => a.href);
    const html = await stored(page, edit, 'field_body');
    await deleteItem(page, edit);
    const flat = html.replace(/>\s+</g, '><');
    assert(flat === '<h2>Harbour walks</h2><p>Bring <strong>good shoes</strong>.</p><ul><li>Pier</li><li>Lock</li><li>Beach</li></ul><p>See <a href="https://example.com">https://example.com</a></p>', `stored ${html}`);
    return me;
  },

  async 'turn a paragraph of a post into a quote'(page) {
    const [, path] = await posts(page);
    const before = await stored(page, path, 'field_body');
    const last = before.match(/<p>[^<]*<\/p>(?=\s*$)/)[0];
    await page.goto(path);
    const me = new Person(page);
    const body = editor(page, 'field_body');
    if (BEFORE) {
      // To the end of the text, and to the start of its last paragraph.
      await me.into(body);
      await body.evaluate((e) => e.setSelectionRange(e.value.length, e.value.length));
      await me.key('End');
      await me.type('</blockquote>');
      if (KEYBOARD) await me.key('ArrowLeft', '</blockquote>'.length + last.length);
      else {
        await body.evaluate((e, l) => e.setSelectionRange(e.value.lastIndexOf(l), e.value.lastIndexOf(l)), last);
        me.clicks++;
      }
      await me.type('<blockquote>');
    } else {
      if (KEYBOARD) {
        await me.into(body);
        await me.key('ControlOrMeta+ArrowDown');
        await me.key('ControlOrMeta+End');
      } else await me.into(body.locator('p').last());
      await me.press(tool(page, 'Quote'));
    }
    await me.save();
    const after = await stored(page, path, 'field_body');
    assert(after === before.replace(last, `<blockquote>${last}</blockquote>`), `stored ${after}`);
    await setBody(page, path, before);
    return me;
  },

  async 'give a field the rich text editor'(page) {
    if (BEFORE) return null;
    const path = `${BASE}/admin/structure/types/page/fields/body/edit`;
    await page.goto(path);
    const me = new Person(page);
    assert(await page.getByLabel('Plain text box').isChecked(), 'an existing field starts as it was');
    await me.press(page.getByLabel('Rich text editor', { exact: true }));
    await me.save();
    await page.goto(`${BASE}/admin/content/add/page`);
    assert((await page.getByRole('toolbar').count()) === 1, 'the field has the editor');
    await setUp(page, path, (p) => p.getByLabel('Plain text box').check());
    return me;
  },

  async 'edit a post with no JavaScript'(page, browser) {
    const [, , path] = await posts(page);
    const before = await stored(page, path, 'field_body');
    const context = await browser.newContext({ javaScriptEnabled: false, storageState: await page.context().storageState() });
    const plain = await context.newPage();
    await plain.goto(path);
    const me = new Person(plain);
    const body = plain.locator('textarea[name="field_body"]');
    assert(await body.isVisible(), 'the text box is there');
    await me.into(body);
    await me.key('ControlOrMeta+ArrowDown');
    await me.key('ControlOrMeta+End');
    await me.type('<p>One more line.</p>');
    await me.save();
    await context.close();
    const after = await stored(page, path, 'field_body');
    assert(after === `${before}<p>One more line.</p>`, `stored ${after}`);
    await setBody(page, path, before);
    return me;
  },

  async "a hosted site's owner corrects a page and its translation"(page, browser) {
    const context = await browser.newContext();
    const owner = await context.newPage();
    const { edit, translate, remove } = await house(owner);
    const me = new Person(owner);
    try {
      if (!BEFORE) {
        await owner.goto(`${STAY}/admin/structure/types/${TYPE}/fields/body/edit`);
        await me.press(owner.getByLabel('Rich text editor', { exact: true }));
        await me.save();
      }
      const switching = [me.clicks, me.keys];
      for (const [path, from, to, source] of [
        [edit, 'four', 'six', HOUSE.en],
        [translate, 'quattro', 'sei', HOUSE.it],
      ]) {
        await owner.goto(path);
        await me.select(editor(owner, 'body'), from);
        await me.type(to);
        await me.save();
        const after = await stored(owner, path, 'body');
        assert(after === source.replace(from, to), `stored ${after}`);
      }
      me.note = `of which switching the field ${switching.join(' + ')}`;
    } finally {
      await remove();
      await context.close();
    }
    return me;
  },
};

async function setBody(page, path, value) {
  await setUp(page, path, (p) =>
    p.locator('textarea[name="field_body"]').evaluate((e, v) => {
      e.value = v;
    }, value),
  );
}

/** The hosted site's own format, page type and page with its translation, all
 * made by its owner through the forms. */
async function house(page) {
  await login(page, STAY, 'stella', process.env.STAY_PASSWORD);
  await setUp(page, `${STAY}/admin/config/formats/add`, async (p) => {
    await p.fill('[name=name]', 'House pages');
    await p.fill('[name=format]', FORMAT);
    await p.locator('[name=filter]').selectOption('html').catch(() => p.check('[name=filter][value=html]'));
    await p.fill('[name=allowed_tags]', 'p h2 h3 strong em a ul ol li dl dt dd br');
    await p.fill('[name=allowed_attributes]', 'a: href\nh2: id\nh3: id');
  });
  await setUp(page, `${STAY}/admin/structure/types/add`, async (p) => {
    await p.fill('[name=label]', 'House page');
    await p.fill('[name=machine_name]', TYPE);
  });
  await setUp(page, `${STAY}/admin/structure/types/${TYPE}/fields`, async (p) => {
    await p.fill('[name=label]', 'Body');
    await p.fill('[name=name]', 'body');
    await p.locator('[name=field_type]').selectOption('text_long');
  });
  for (const permission of GRANTED) operator('add', permission);
  if (!BEFORE) {
    await setUp(page, `${STAY}/admin/structure/types/${TYPE}/fields/body/edit`, (p) => p.getByLabel('Plain text box').check());
  }
  await setUp(page, `${STAY}/admin/content/add/${TYPE}`, async (p) => {
    await p.fill('#title', 'The lemon house');
    await p.fill('[name=body]', HOUSE.en);
    await p.locator('[name=body_format]').selectOption(FORMAT);
  });
  await page.goto(`${STAY}/admin/content`);
  const edit = await page.locator('main a[href$="/edit"]').first().evaluate((a) => a.href);
  const translate = edit.replace(/\/edit$/, '/translate/it');
  await setUp(page, translate, async (p) => {
    await p.fill('#title', 'La casa dei limoni');
    await p.fill('[name=body]', HOUSE.it);
  });
  const remove = async () => {
    await deleteItem(page, edit);
    await confirm(page, `${STAY}/admin/config/formats/${FORMAT}/delete`);
    for (const permission of GRANTED) operator('remove', permission);
  };
  return { edit, translate, remove };
}

async function shots(page, browser) {
  mkdirSync(OUT, { recursive: true });
  const [, path] = await posts(page);
  const original = await stored(page, path, 'field_body');
  const results = {};
  const capture = async (p, name, { axe = true } = {}) => {
    for (const width of [1440, 390]) {
      for (const colorScheme of ['light', 'dark']) {
        await p.setViewportSize({ width, height: 900 });
        await p.emulateMedia({ colorScheme, reducedMotion: 'reduce' });
        if (axe) {
          const { violations, passes } = await new AxeBuilder({ page: p }).withTags(['wcag2a', 'wcag2aa', 'wcag21a', 'wcag21aa', 'wcag22aa']).analyze();
          results[`${name} ${width} ${colorScheme}`] = `${violations.length} violations, ${passes.length} rules passed${violations.map((v) => ` ${v.id}: ${v.nodes.map((n) => n.target).join(' ')}`).join('')}`;
        }
        await p.screenshot({ path: `${OUT}/${name}-${width}-${colorScheme}.png` });
      }
    }
    await p.setViewportSize({ width: 1440, height: 900 });
    await p.emulateMedia({ colorScheme: 'light' });
    await p.screenshot({ path: `${OUT}/${name}-full.png`, fullPage: true });
  };
  const text = original.replace(/(<p>[^<]*<\/p>)(<p>[^<]*<\/p>)/, '<h2>Why size matters</h2>$1<ul><li>Indexes grow</li><li>Caches miss</li></ul><blockquote>$2</blockquote>').replace(/(<p>)(\w+)/, '$1<strong>$2</strong>');
  await setBody(page, path, text);
  try {
    await page.goto(path);
    await editor(page).evaluate((e) => e.closest('.form-item').scrollIntoView());
    await capture(page, 'item-form');
    const me = new Person(page);
    await me.select(editor(page), 'Indexes grow');
    await page.keyboard.press('ControlOrMeta+k');
    await page.getByLabel('Address').fill('javascript:alert(1)');
    await page.keyboard.press('Enter');
    await capture(page, 'link-dialog');
    await page.keyboard.press('Escape');
    const context = await browser.newContext({ javaScriptEnabled: false, storageState: await page.context().storageState() });
    const plain = await context.newPage();
    await plain.goto(path);
    // axe is a script, so it cannot run here: the textarea is the one every
    // plain field has, which the harness's own specs check.
    await capture(plain, 'item-form-no-javascript', { axe: false });
    await context.close();
  } finally {
    await setBody(page, path, original);
  }
  await page.goto(`${BASE}/admin/structure/types/blog/fields/field_body/edit`);
  await capture(page, 'field-settings');
  const context = await browser.newContext();
  const owner = await context.newPage();
  const { edit, translate, remove } = await house(owner);
  try {
    await setUp(owner, `${STAY}/admin/structure/types/${TYPE}/fields/body/edit`, (p) => p.getByLabel('Rich text editor', { exact: true }).check());
    await owner.goto(translate);
    assert((await owner.getByRole('toolbar').count()) === 1, 'the translation form has the editor');
    await capture(owner, 'translation-form');
    await owner.goto(edit);
    await capture(owner, 'hosted-item-form');
  } finally {
    await remove();
    await context.close();
  }
  return results;
}

const browser = await chromium.launch();
try {
  const page = await (await browser.newContext({ viewport: { width: 1440, height: 900 } })).newPage();
  page.on('pageerror', (e) => console.error('page error', e.message));
  await login(page, BASE, 'gen_admin', process.env.ADMIN_A11Y_PASSWORD);
  if (MODE === 'shots') console.log(JSON.stringify(await shots(page, browser), null, 2));
  else {
    const only = process.argv[3];
    for (const [name, run] of Object.entries(tasks)) {
      if (only && !name.includes(only)) continue;
      const me = await run(page, browser);
      console.log(JSON.stringify(me ? { task: name, clicks: me.clicks, keys: me.keys, note: me.note } : { task: name, note: 'not possible' }));
    }
  }
} finally {
  await browser.close();
}
