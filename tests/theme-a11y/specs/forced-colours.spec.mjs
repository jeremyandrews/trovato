// Forced colours (Windows High Contrast): focus is still visible, and every
// button and field keeps an edge, since the theme's fills are gone. A
// checkbox or radio the browser draws itself (`appearance: auto`) keeps
// the system's own; one with no class of the theme's must be one of those.
import { expect } from '@playwright/test';
import { focusVisible } from './checks.mjs';
import { eachView, palettes, shoot } from './demo.mjs';

eachView(async (page, view) => {
  await page.emulateMedia({ forcedColors: 'active' });
  await focusVisible(page);
  // For the contact sheet: a link and then a button focused by the keyboard.
  if (view.page === 'login' && view.width === 1440 && view.palette === palettes[0]) {
    await page.focus('#remember_me');
    for (const control of ['link', 'button']) {
      await page.keyboard.press('Tab');
      await shoot(page, `forced-colours-${view.scheme}-${control}`);
    }
  }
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
        .filter((el) => ['checkbox', 'radio'].includes(el.type) && !el.classList.length && !native(el))
        .map(name),
    };
  });
  expect(edgeless, 'buttons and fields with no edge').toEqual([]);
  expect(drawn, 'checkboxes and radios with no theme class not drawn by the browser').toEqual([]);
}, 'forced colours');
