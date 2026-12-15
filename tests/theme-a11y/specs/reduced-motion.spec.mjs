// WCAG 2.3.3: asked for reduced motion, no element or pseudo-element runs a
// transition or an animation longer than 0.01s.
import { expect } from '@playwright/test';
import { helpers } from './checks.mjs';
import { eachView } from './demo.mjs';

eachView(async (page) => {
  await page.emulateMedia({ reducedMotion: 'reduce' });
  await helpers(page);
  const moving = await page.evaluate(() => {
    const longest = (list) =>
      Math.max(0, ...list.split(',').map((t) => parseFloat(t) / (t.trim().endsWith('ms') ? 1000 : 1)));
    const moving = [];
    for (const el of document.querySelectorAll('*')) {
      for (const pseudo of [null, '::before', '::after']) {
        const style = getComputedStyle(el, pseudo);
        const transition = longest(style.transitionDuration);
        const animation = style.animationName === 'none' ? 0 : longest(style.animationDuration);
        if (transition > 0.01 || animation > 0.01) {
          moving.push(`${window.a11y.name(el)}${pseudo ?? ''}: ${Math.max(transition, animation)}s`);
        }
      }
    }
    return moving;
  });
  expect(moving, 'motion longer than 0.01s').toEqual([]);
}, 'reduced motion');
