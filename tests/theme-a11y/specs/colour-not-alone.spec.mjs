// WCAG 1.4.1: colour is never the only signal. A link in running text is
// underlined, and an element in a state differs from its plain state by
// more than colour, size or opacity: its weight, a text line, a border or
// outline, generated content, an icon, or words saying so. The states: the
// current page's menu link (against another link of its menu); a control
// disabled, an item selected or pressed and a field marked invalid (each
// against itself without the state); and the register form submitted
// invalid and then valid (each answered in words the page did not show
// before).
import { expect } from '@playwright/test';
import { helpers } from './checks.mjs';
import { eachView, palettes, shoot } from './demo.mjs';

async function expectMarked(page) {
  await helpers(page);
  const { plainLinks, unmarked } = await page.evaluate(() => {
    const { name, inSentence } = window.a11y;
    // A focused control would lose its focus ring when disabled.
    document.activeElement?.blur();
    const look = (el, { words = true } = {}) => {
      const style = getComputedStyle(el);
      const line = (width, kind) => (parseFloat(width) > 0 && !['none', 'hidden'].includes(kind) ? `${width} ${kind}` : 'none');
      const content = (pseudo) => getComputedStyle(el, pseudo).content.replace(/^normal$/, 'none');
      return JSON.stringify([
        style.fontWeight,
        style.textDecorationLine,
        ['Top', 'Right', 'Bottom', 'Left'].map((side) => line(style[`border${side}Width`], style[`border${side}Style`])),
        line(style.outlineWidth, style.outlineStyle),
        content('::before'),
        content('::after'),
        el.querySelectorAll('svg, img').length,
        words && el.innerText,
      ]);
    };
    // Whether `el` looks different with `toggle(el, true)` than without.
    const changes = (el, toggle) => {
      const plain = look(el);
      toggle(el, true);
      const marked = look(el);
      toggle(el, false);
      return plain !== marked;
    };
    const unmarked = [];
    for (const current of document.querySelectorAll('nav [aria-current]:not([aria-current="false"])')) {
      const others = (scope) => [...(scope?.querySelectorAll('a') ?? [])].filter((a) => !a.hasAttribute('aria-current'));
      const [other] = [...others(current.closest('ul, ol')), ...others(current.closest('nav'))];
      if (other && look(current, { words: false }) === look(other, { words: false })) {
        unmarked.push(`${name(current)}: current`);
      }
    }
    for (const attribute of ['aria-selected', 'aria-pressed', 'aria-invalid']) {
      for (const el of document.querySelectorAll(`[${attribute}="true"]`)) {
        if (!changes(el, (it, on) => it.setAttribute(attribute, String(on)))) unmarked.push(`${name(el)}: ${attribute}`);
      }
    }
    // The browser draws a native checkbox or radio, disabled or not.
    const native = (el) => ['checkbox', 'radio'].includes(el.type) && getComputedStyle(el).appearance === 'auto';
    for (const control of document.querySelectorAll('button, input:not([type="hidden"]), select, textarea')) {
      if (!control.checkVisibility() || control.disabled || native(control)) continue;
      if (!changes(control, (it, on) => (it.disabled = on))) unmarked.push(`${name(control)}: disabled`);
    }
    const plainLinks = [...document.querySelectorAll('a[href]')]
      .filter((a) => a.checkVisibility() && inSentence(a) && !getComputedStyle(a).textDecorationLine.includes('underline'))
      .map(name);
    return { plainLinks, unmarked };
  });
  expect(plainLinks, 'links in running text without an underline').toEqual([]);
  expect(unmarked, 'states shown by colour alone').toEqual([]);
}

// The words the page shows in its messages that it did not show before
// `act`.
async function newWords(page, act) {
  const said = () =>
    page.locator('main :is([role="alert"], [role="status"], .message, .notice)').evaluateAll((all) =>
      all.filter((el) => el.checkVisibility()).map((el) => el.innerText.trim()).filter(Boolean));
  const before = await said();
  await act();
  return (await said()).filter((text) => !before.includes(text));
}

eachView(async (page, view) => {
  await expectMarked(page);
  // For the contact sheet: the post's text as a reader without green cones
  // sees it, its link told apart by the underline.
  if (view.page === 'thread' && view.width === 1440 && view.palette === palettes[0]) {
    const cdp = await page.context().newCDPSession(page);
    await cdp.send('Emulation.setEmulatedVisionDeficiency', { type: 'deuteranopia' });
    await page.getByRole('link', { name: 'the fig tree' }).scrollIntoViewIfNeeded();
    await shoot(page, `deuteranopia-${view.scheme}`);
    await cdp.send('Emulation.setEmulatedVisionDeficiency', { type: 'none' });
  }
  if (view.page !== 'register') return;
  const user = `colour${Date.now()}${Math.floor(Math.random() * 1e6)}`;
  const submit = (confirm) => async () => {
    await page.fill('#password', 'colour-check-only');
    await page.fill('#confirm_password', confirm);
    await page.click('#op');
    await page.waitForLoadState();
  };
  await page.fill('#username', user);
  await page.fill('#mail', `${user}@example.com`);
  expect(await newWords(page, submit('something-else-entirely')), 'an invalid submission says why').not.toEqual([]);
  await expectMarked(page);
  expect(await newWords(page, submit('colour-check-only')), 'a valid submission says so').not.toEqual([]);
}, 'colour not alone');
