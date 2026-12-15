// The checks more than one spec runs: axe, reflow, text spacing and focus. Each
// takes an opened page and fails its test on what it finds.
import { expect } from '@playwright/test';
import AxeBuilder from '@axe-core/playwright';
import { PNG } from 'pngjs';
import { record } from './demo.mjs';

// What every check measures in the page: whether a box is clipped to a pixel
// (visually hidden), a name for an element (numbered, so two alike stay
// apart), whether a link sits inline in running text (a block that holds
// more text than the link), the box a control is drawn in (its label, when
// it is clipped to a pixel), whether the browser draws it (a native checkbox
// or radio), and its four borders and outline as drawn.
export async function helpers(page) {
  await page.evaluate(() => {
    const numbers = new WeakMap();
    let counted = 0;
    const block = (el) => (getComputedStyle(el).display === 'inline' ? block(el.parentElement) : el);
    window.a11y ??= {
      tiny: (box) => box.width <= 1 || box.height <= 1,
      name(el) {
        if (!numbers.has(el)) numbers.set(el, (counted += 1));
        const label = (el.textContent || el.getAttribute('name') || '').replace(/\s+/g, ' ').trim().slice(0, 30);
        return `${el.tagName.toLowerCase()}${[...el.classList].map((c) => `.${c}`).join('')} "${label}" #${numbers.get(el)}`;
      },
      inSentence: (el) =>
        getComputedStyle(el).display === 'inline' && block(el).textContent.trim() !== el.textContent.trim(),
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
// edge, except inside a `pre` or `table` that scrolls on its own.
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
        const container = el.parentElement?.closest('pre, table');
        if (container && (scrolls(container) || scrolls(container.parentElement))) return false;
        return box.left < -0.5 || box.right > html.clientWidth + 0.5;
      })
      .map((el) => `${el.tagName.toLowerCase()}.${[...el.classList].join('.')}`);
    return { scroll: html.scrollWidth, client: html.clientWidth, outside };
  });
  expect(scroll, 'the page scrolls sideways').toBeLessThanOrEqual(client);
  expect(outside, 'boxes past an edge').toEqual([]);
}

// WCAG 1.4.12, the values of the W3C's text spacing bookmarklet. Needs a
// context with `bypassCSP`, since the sheet is inline.
const SPACING =
  '* { line-height: 1.5 !important; letter-spacing: 0.12em !important; word-spacing: 0.16em !important; }' +
  ' p { margin-bottom: 2em !important; }';

// With the spacing applied, no element that clips its overflow has text
// past its bottom edge, and no box overlaps a sibling, that did not before.
export async function keepsTextSpacing(page) {
  await helpers(page);
  const before = await page.evaluate(spacingFaults);
  await page.addStyleTag({ content: SPACING });
  const after = await page.evaluate(spacingFaults);
  const added = (kind) => after[kind].filter((fault) => !before[kind].includes(fault));
  expect(added('clipped'), 'clipped once the text is spaced').toEqual([]);
  expect(added('overlaps'), 'overlapping a sibling once the text is spaced').toEqual([]);
}

function spacingFaults() {
  const { tiny, name } = window.a11y;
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
  const boxes = (el) =>
    getComputedStyle(el).display === 'inline' ? [...el.getClientRects()] : [el.getBoundingClientRect()];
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
  return { clipped, overlaps };
}

// Tab through every control from the top of the page: each shows a focus
// indicator (the box around it, 8px wider, changes in at least twice as
// many pixels as its outline's length), nothing covers it, and it is a
// target at least 24 by 24 unless it is a link in running text (WCAG 2.5.8).
export async function focusVisible(page) {
  await helpers(page);
  // Start before the first control, whatever a form focused on load:
  // focusing the body moves where Tab starts from.
  await page.evaluate(() => {
    document.body.tabIndex = -1;
    document.body.focus();
    document.body.removeAttribute('tabindex');
  });
  const viewport = page.viewportSize();
  const faults = [];
  let stops = 0;
  for (;;) {
    await page.keyboard.press('Tab');
    const stop = await page.evaluate(focusedStop);
    if (!stop) break;
    stops += 1;
    expect(stops, 'tab stops').toBeLessThan(400);
    if (stop.covered) faults.push(`${stop.name}: covered by ${stop.covered}`);
    if (stop.target) faults.push(`${stop.name}: target ${stop.target}`);
    const area = around(stop.rects, viewport);
    const shot = () => page.screenshot({ clip: area, animations: 'disabled', caret: 'hide' });
    const focused = await shot();
    await page.evaluate(() => window.focusWalk.at(-1).blur());
    const plain = await shot();
    await page.evaluate(() => window.focusWalk.at(-1).focus({ preventScroll: true }));
    const needed = 2 * stop.rects.reduce((n, r) => n + 2 * (r.width + r.height), 0);
    const changed = changedPixels(focused, plain);
    if (changed < needed) faults.push(`${stop.name}: focus changes ${changed} pixels of ${Math.ceil(needed)}`);
  }
  expect(stops, 'tab stops').toBeGreaterThan(0);
  expect(faults, 'focus').toEqual([]);
}

// The element Tab just reached, or null once Tab has left the page or come
// round again. A control drawn by its label (one clipped to a pixel) shows
// its focus there. Clicking its label works it too, so either the control
// or its label may be the 24 by 24 target.
function focusedStop() {
  const { tiny, name, inSentence, drawn: drawnIn } = window.a11y;
  const el = document.activeElement;
  window.focusWalk ??= [];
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
    covered: hit && (drawn.contains(hit) || el.contains(hit)) ? null : hit ? name(hit) : 'nothing',
    target: small ? `${target.width.toFixed(1)} by ${target.height.toFixed(1)}` : null,
  };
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
