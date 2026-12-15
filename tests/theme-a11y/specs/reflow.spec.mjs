// WCAG 1.4.10 at 320 by 256 CSS pixels: the page never scrolls sideways,
// and no box sits past either edge, except inside a `pre` or `table` that
// scrolls on its own.
import { expect } from '@playwright/test';
import { open, pages, test } from './demo.mjs';

for (const [name, address, shows] of pages) {
  test(`${name} reflows at 320 by 256`, async ({ page }) => {
    await page.setViewportSize({ width: 320, height: 256 });
    await open(page, address, shows);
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
  });
}
