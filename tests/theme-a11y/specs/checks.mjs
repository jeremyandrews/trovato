// The checks the specs run, which checks.spec.mjs tries on faulty pages. Each
// takes an opened page and fails its test on what it finds.
import { expect } from '@playwright/test';
import AxeBuilder from '@axe-core/playwright';
import { PNG } from 'pngjs';
import { record } from './demo.mjs';

// What every check measures in the page: whether a box is clipped to a pixel
// (visually hidden), a name for an element (numbered, so two alike stay
// apart), whether a link sits in running text (the block around it has
// words outside its links), the box a control is drawn in (its label, when
// it is clipped to a pixel), whether the browser draws it (a native checkbox
// or radio), and its four borders and outline as drawn.
export async function helpers(page) {
  await page.evaluate(() => {
    const numbers = new WeakMap();
    let counted = 0;
    const block = (el) => (getComputedStyle(el).display === 'inline' ? block(el.parentElement) : el);
    const words = (el) => {
      const text = el.cloneNode(true);
      for (const link of text.querySelectorAll('a')) link.remove();
      return /\p{L}/u.test(text.textContent);
    };
    window.a11y ??= {
      tiny: (box) => box.width <= 1 || box.height <= 1,
      name(el) {
        if (!numbers.has(el)) numbers.set(el, (counted += 1));
        const label = (el.textContent || el.getAttribute('name') || '').replace(/\s+/g, ' ').trim().slice(0, 30);
        return `${el.tagName.toLowerCase()}${[...el.classList].map((c) => `.${c}`).join('')} "${label}" #${numbers.get(el)}`;
      },
      inSentence: (el) => el.matches('a[href]') && words(block(el.parentElement)),
      drawn: (el) => (window.a11y.tiny(el.getBoundingClientRect()) && el.labels?.[0]) || el,
      native: (el) => ['checkbox', 'radio'].includes(el.type) && getComputedStyle(el).appearance === 'auto',
      edges(el) {
        const style = getComputedStyle(el);
        const line = (width, kind) => (parseFloat(width) > 0 && !['none', 'hidden'].includes(kind) ? `${width} ${kind}` : 'none');
        return [
          ...['Top', 'Right', 'Bottom', 'Left'].map((side) => line(style[`border${side}Width`], style[`border${side}Style`])),
          line(style.outlineWidth, style.outlineStyle),
        ];
      },
    };
  });
}

const TAGS = ['wcag2a', 'wcag2aa', 'wcag21a', 'wcag21aa', 'wcag22aa'];
// The violations axe finds on the opened page, its incomplete results kept
// in axe.jsonl beside `view`.
export async function axeViolations(page, view) {
  const axe = await new AxeBuilder({ page }).withTags(TAGS).analyze();
  record('axe.jsonl', { ...view, violations: axe.violations.length, incomplete: axe.incomplete.map((r) => r.id) });
  return axe.violations.map((v) => ({ id: v.id, nodes: v.nodes.map((n) => n.target.join(' ')) }));
}

// WCAG 1.4.10: the page never scrolls sideways, and no box sits past either
// edge, except inside a `pre`, a `table` or a table's scroll box
// (`.table-scroll`, display::format::scroll_tables) that scrolls on its own.
export async function reflows(page) {
  const { scroll, client, outside } = await page.evaluate(() => {
    const html = document.documentElement;
    const scrolls = (el) => ['auto', 'scroll'].includes(getComputedStyle(el).overflowX);
    const outside = [...document.body.querySelectorAll('*')]
      .filter((el) => {
        const box = el.getBoundingClientRect();
        if (box.width <= 1 || box.height <= 1 || !el.checkVisibility()) return false;
        // The skip link, kept off screen on purpose until focused; the
        // structure check sees it come into view.
        if (el.closest('a[href="#main-content"]')) return false;
        const container = el.parentElement?.closest('pre, table, .table-scroll');
        if (container && (scrolls(container) || scrolls(container.parentElement))) return false;
        return box.left < -0.5 || box.right > html.clientWidth + 0.5;
      })
      .map((el) => `${el.tagName.toLowerCase()}.${[...el.classList].join('.')}`);
    return { scroll: html.scrollWidth, client: html.clientWidth, outside };
  });
  expect(scroll, 'the page scrolls sideways').toBeLessThanOrEqual(client);
  expect(outside, 'boxes past an edge').toEqual([]);
}

// WCAG 1.4.12, the values of the W3C's text spacing bookmarklet.
const SPACING =
  '* { line-height: 1.5 !important; letter-spacing: 0.12em !important; word-spacing: 0.16em !important; }' +
  ' p { margin-bottom: 2em !important; }';

// With the spacing applied, no element that clips its overflow has text
// past its bottom edge, and no box overlaps a sibling, that did not before.
export async function keepsTextSpacing(page) {
  await helpers(page);
  const before = await page.evaluate(spacingFaults);
  // A constructed sheet, since an inline <style> is refused by the admin pages' policy.
  await page.evaluate((css) => {
    const sheet = new CSSStyleSheet();
    sheet.replaceSync(css);
    document.adoptedStyleSheets = [...document.adoptedStyleSheets, sheet];
  }, SPACING);
  const after = await page.evaluate(spacingFaults);
  const added = (kind) => {
    const seen = new Set(before[kind]);
    return after[kind].filter((fault) => !seen.has(fault));
  };
  expect(added('clipped'), 'clipped once the text is spaced').toEqual([]);
  expect(added('overlaps'), 'overlapping a sibling once the text is spaced').toEqual([]);
}

function spacingFaults() {
  const { tiny, name } = window.a11y;
  // A sticky box covers whatever scrolls under it, so what it overlaps
  // follows the scroll position, not the text: it is measured in the flow.
  const stuck = [...document.body.querySelectorAll('*')].filter((el) => getComputedStyle(el).position === 'sticky');
  stuck.forEach((el) => el.style.setProperty('position', 'static', 'important'));
  const shown = new Set(
    [...document.body.querySelectorAll('*')].filter(
      (el) => el.checkVisibility() && !tiny(el.getBoundingClientRect()),
    ),
  );
  const clipped = [...shown]
    .filter((el) => {
      const style = getComputedStyle(el);
      return (style.overflowX !== 'visible' || style.overflowY !== 'visible') && el.scrollHeight > el.clientHeight + 1;
    })
    .map(name);
  // An inline box is its line fragments, so two links on one line, or a
  // link wrapping past its neighbour, are judged by the text they draw.
  const measured = new Map();
  const boxes = (el) => {
    if (!measured.has(el)) {
      const inline = getComputedStyle(el).display === 'inline';
      measured.set(el, inline ? [...el.getClientRects()] : [el.getBoundingClientRect()]);
    }
    return measured.get(el);
  };
  const meet = (a, b) =>
    Math.min(a.right, b.right) - Math.max(a.left, b.left) > 0.5 &&
    Math.min(a.bottom, b.bottom) - Math.max(a.top, b.top) > 0.5;
  const overlaps = [];
  for (const parent of new Set([...shown].map((el) => el.parentElement))) {
    const children = [...parent.children].filter((el) => shown.has(el));
    children.forEach((a, i) => {
      for (const b of children.slice(i + 1)) {
        if (boxes(a).some((r) => boxes(b).some((s) => meet(r, s)))) overlaps.push(`${name(a)} over ${name(b)}`);
      }
    });
  }
  stuck.forEach((el) => el.style.removeProperty('position'));
  return { clipped, overlaps };
}

// Tab through every control from the top of the page, reaching every one
// (a radio through the checked or first of its group): each shows a focus
// indicator (the box around it, 8px wider, changes in at least twice as
// many pixels as its outline's length), nothing covers it, and it is a
// target at least 24 by 24 unless it is a link in running text (WCAG 2.5.8).
export async function focusVisible(page) {
  await helpers(page);
  // Start before the first control, whatever a form focused on load:
  // focusing the body moves where Tab starts from.
  await page.evaluate(() => {
    window.focusWalk = [];
    document.body.tabIndex = -1;
    document.body.focus();
    document.body.removeAttribute('tabindex');
  });
  const viewport = page.viewportSize();
  const faults = [];
  let stops = 0;
  // Two pictures a stop are most of the walk's time, so the page is made
  // still once for the whole walk and each is one call to the browser,
  // where `page.screenshot` prepares and restores the page around each.
  const browser = await page.context().newCDPSession(page);
  const shot = async ({ x, y, width, height }, [left, top]) => {
    const { data } = await browser.send('Page.captureScreenshot', {
      format: 'png',
      clip: { x: x + left, y: y + top, width, height, scale: 1 },
      captureBeyondViewport: false,
      optimizeForSpeed: true,
    });
    return Buffer.from(data, 'base64');
  };
  await page.evaluate(holdStill);
  for (;;) {
    await page.keyboard.press('Tab');
    const stop = await page.evaluate(focusedStop);
    if (!stop) break;
    stops += 1;
    expect(stops, 'tab stops').toBeLessThan(400);
    if (stop.covered) faults.push(`${stop.name}: covered by ${stop.covered}`);
    if (stop.target) faults.push(`${stop.name}: target ${stop.target}`);
    const area = around(stop.rects, viewport);
    const focused = await shot(area, stop.scroll);
    const scroll = await page.evaluate(() => {
      window.focusWalk.at(-1).blur();
      return window.stillness.settle();
    });
    const plain = await shot(area, scroll);
    await page.evaluate(() => window.focusWalk.at(-1).focus({ preventScroll: true }));
    const needed = 2 * stop.rects.reduce((n, r) => n + 2 * (r.width + r.height), 0);
    const changed = changedPixels(focused, plain);
    if (changed < needed) faults.push(`${stop.name}: focus changes ${changed} pixels of ${Math.ceil(needed)}`);
  }
  await page.evaluate(() => window.stillness.release());
  await browser.detach();
  expect(stops, 'tab stops').toBeGreaterThan(0);
  faults.push(...(await page.evaluate(unreached)));
  expect(faults, 'focus').toEqual([]);
}

// Holds the page still until `release`, as Playwright's own screenshots do
// around each one: no caret, a transition or animation with an end at its
// end, an endless one off. `settle` ends what the last change started and
// returns the scroll position, which a picture's clip is counted from.
function holdStill() {
  const carets = [...document.querySelectorAll('input, textarea, [contenteditable]')].map((el) => {
    const was = [el.style.getPropertyValue('caret-color'), el.style.getPropertyPriority('caret-color')];
    el.style.setProperty('caret-color', 'transparent', 'important');
    return [el, was];
  });
  const endless = new Set();
  const end = () => {
    for (const animation of document.getAnimations()) {
      if (!animation.effect || animation.playbackRate === 0 || endless.has(animation)) continue;
      if (animation.timeline instanceof ScrollTimeline) continue;
      if (Number.isFinite(animation.effect.getComputedTiming().endTime)) {
        animation.finish();
      } else {
        animation.cancel();
        endless.add(animation);
      }
    }
  };
  const events = ['transitionrun', 'animationstart'];
  for (const event of events) document.addEventListener(event, end);
  end();
  window.stillness = {
    settle() {
      end();
      return [window.scrollX, window.scrollY];
    },
    release() {
      for (const event of events) document.removeEventListener(event, end);
      for (const [el, [value, priority]] of carets) el.style.setProperty('caret-color', value, priority);
      for (const animation of endless) animation.play();
    },
  };
}

// The element Tab just reached, or null once Tab has left the page or come
// round again. A control drawn by its label (one clipped to a pixel) shows
// its focus there. Clicking its label works it too, so either the control
// or its label may be the 24 by 24 target.
function focusedStop() {
  const { tiny, name, inSentence, drawn: drawnIn } = window.a11y;
  const el = document.activeElement;
  if (!el || el === document.body || window.focusWalk.includes(el)) return null;
  window.focusWalk.push(el);
  const drawn = drawnIn(el);
  const rects = [...drawn.getClientRects()]
    .filter((r) => !tiny(r))
    .map(({ x, y, width, height }) => ({ x, y, width, height }));
  const [first] = rects;
  const hit = first && document.elementFromPoint(first.x + first.width / 2, first.y + first.height / 2);
  const big = (box) => box.width >= 24 - 0.01 && box.height >= 24 - 0.01;
  const targets = [el, ...(el.labels ?? [])].map((it) => it.getBoundingClientRect());
  const target = targets.at(-1);
  const small = !inSentence(el) && !targets.some(big);
  return {
    name: name(el),
    rects,
    scroll: window.stillness.settle(),
    covered: hit && (drawn.contains(hit) || el.contains(hit)) ? null : hit ? name(hit) : 'nothing',
    target: small ? `${target.width.toFixed(1)} by ${target.height.toFixed(1)}` : null,
  };
}

// The controls Tab never reached on its way round.
function unreached() {
  const walked = new Set(window.focusWalk);
  const grouped = (el) =>
    el.type === 'radio' && window.focusWalk.some((it) => it.type === 'radio' && it.name === el.name && it.form === el.form);
  return [...document.querySelectorAll('a[href], button, input:not([type="hidden"]), select, textarea, [tabindex], summary')]
    .filter((el) => el.tabIndex >= 0 && !el.disabled && el.checkVisibility({ visibilityProperty: true }) && !walked.has(el) && !grouped(el))
    .map((el) => `${window.a11y.name(el)}: never reached by Tab`);
}

// The union of `rects` grown by 8px, kept inside the viewport.
function around(rects, viewport) {
  const x = Math.max(0, Math.min(...rects.map((r) => r.x)) - 8);
  const y = Math.max(0, Math.min(...rects.map((r) => r.y)) - 8);
  const right = Math.min(viewport.width, Math.max(...rects.map((r) => r.x + r.width)) + 8);
  const bottom = Math.min(viewport.height, Math.max(...rects.map((r) => r.y + r.height)) + 8);
  return { x, y, width: right - x, height: bottom - y };
}

function changedPixels(a, b) {
  const [x, y] = [PNG.sync.read(a).data, PNG.sync.read(b).data];
  let changed = 0;
  for (let i = 0; i < x.length; i += 4) {
    if (x[i] !== y[i] || x[i + 1] !== y[i + 1] || x[i + 2] !== y[i + 2]) changed += 1;
  }
  return changed;
}

// WCAG 1.4.1: a link in running text is underlined, and an element in a
// state differs from its plain state by more than colour, size or opacity:
// its weight, a text line, a border or outline, generated content, an icon,
// or words saying so. The states: a menu's current link (against each other
// link of its menu); a control disabled, an item selected or pressed and a
// field marked invalid (each against itself without the state).
export async function expectMarked(page) {
  await helpers(page);
  const { plainLinks, unmarked } = await page.evaluate(() => {
    const { name, inSentence, native, edges } = window.a11y;
    // A focused control would lose its focus ring when disabled.
    document.activeElement?.blur();
    const look = (el, { words = true } = {}) => {
      const style = getComputedStyle(el);
      const content = (pseudo) => getComputedStyle(el, pseudo).content.replace(/^normal$/, 'none');
      return JSON.stringify([
        style.fontWeight,
        style.textDecorationLine,
        edges(el),
        content('::before'),
        content('::after'),
        el.querySelectorAll('svg, img').length,
        words && el.innerText,
      ]);
    };
    // Whether `el` looks different with `set(el, true)` than with
    // `set(el, false)`; it is left as it `was`.
    const changes = (el, set, was) => {
      set(el, false);
      const plain = look(el);
      set(el, true);
      const marked = look(el);
      set(el, was);
      return plain !== marked;
    };
    const unmarked = [];
    for (const current of document.querySelectorAll('nav a[aria-current]:not([aria-current="false"])')) {
      const menu = current.closest('ul, ol') ?? current.closest('nav');
      const marked = look(current, { words: false });
      for (const other of menu.querySelectorAll('a:not([aria-current])')) {
        if (look(other, { words: false }) === marked) unmarked.push(`${name(current)}: current, like ${name(other)}`);
      }
    }
    for (const attribute of ['aria-selected', 'aria-pressed', 'aria-invalid']) {
      for (const el of document.querySelectorAll(`[${attribute}="true"]`)) {
        if (!changes(el, (it, on) => it.setAttribute(attribute, String(on)), true)) unmarked.push(`${name(el)}: ${attribute}`);
      }
    }
    // The browser draws a native checkbox or radio, disabled or not.
    for (const control of document.querySelectorAll('button, input:not([type="hidden"]), select, textarea')) {
      if (!control.checkVisibility() || native(control)) continue;
      if (!changes(control, (it, on) => (it.disabled = on), control.disabled)) unmarked.push(`${name(control)}: disabled`);
    }
    const plainLinks = [...document.querySelectorAll('a[href]')]
      .filter((a) => a.checkVisibility() && inSentence(a) && !getComputedStyle(a).textDecorationLine.includes('underline'))
      .map(name);
    return { plainLinks, unmarked };
  });
  expect(plainLinks, 'links in running text without an underline').toEqual([]);
  expect(unmarked, 'states shown by colour alone').toEqual([]);
}

// Every button and field keeps an edge under forced colours, since the
// theme's fills are gone. A checkbox or radio the browser draws itself
// (`appearance: auto`) keeps the system's own; one with no class of the
// theme's (the kernel's are `form-` ones) must be one of those.
export async function expectEdged(page) {
  await helpers(page);
  const { edgeless, drawn } = await page.evaluate(() => {
    const { name, drawn: drawnIn, native, edges } = window.a11y;
    const controls = [...document.querySelectorAll('button, input, select, textarea')].filter((el) =>
      el.checkVisibility(),
    );
    const wide = (edge) => parseFloat(edge) >= 1;
    const edged = (el) => edges(el).slice(0, 4).every(wide) || wide(edges(el)[4]);
    return {
      edgeless: controls.filter((el) => !native(el) && !edged(drawnIn(el))).map(name),
      drawn: controls
        .filter((el) => ['checkbox', 'radio'].includes(el.type) && !native(el))
        .filter((el) => [...el.classList].every((c) => c.startsWith('form-')))
        .map(name),
    };
  });
  expect(edgeless, 'buttons and fields with no edge').toEqual([]);
  expect(drawn, 'checkboxes and radios with no theme class not drawn by the browser').toEqual([]);
}
